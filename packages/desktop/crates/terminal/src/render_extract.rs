//! Incremental `GhosttyRenderState` viewport extraction and `RowId`-keyed row cache for [`VtCore`].

#![forbid(unsafe_code)]

use std::collections::{HashMap, VecDeque, hash_map::Entry};
use std::sync::Arc;

use crate::core::{CachedHyperlinks, SnapshotDirty, VtCore};
use crate::ffi::{
    GHOSTTY_CELL_WIDE_SPACER_HEAD, GHOSTTY_CELL_WIDE_SPACER_TAIL, GHOSTTY_CELL_WIDE_WIDE,
    GHOSTTY_MODE_ANY_MOUSE, GHOSTTY_MODE_BRACKETED_PASTE, GHOSTTY_MODE_FOCUS_EVENT,
    GHOSTTY_MODE_SGR_PIXELS_MOUSE, GhosttyRenderStateColors,
};
use crate::ghostty::HyperlinkRead;
use crate::ghostty::render::{RowView, StyleColor};
use crate::grapheme::Grapheme;
use crate::theme::Rgb;
use crate::types::{
    BgSpan, CellFlags, CursorShape, CursorSnapshot, GridPoint, HyperlinkSpan, HyperlinkView,
    MAX_HYPERLINK_BYTES, MAX_HYPERLINK_SPANS, MAX_HYPERLINK_URIS, RenderedCell, ScrollbarSnapshot,
    TerminalRow, TerminalSnapshot, UnderlineKind,
};

/// Off-screen extracted rows cached while actively scrolled into history (4-10 viewports; trimmed on idle).
const ROW_CACHE_CAP: usize = 256;
/// Off-screen displaced rows kept warm while pinned to the bottom (keeps immediate 1-notch scroll-up warm).
const ACTIVE_ROW_CACHE_CAP: usize = 64;
/// Maximum retained capacity of `VtCore::cells_scratch` between snapshots.
const MAX_CELLS_SCRATCH_CAP: usize = 512;
/// Maximum retained capacity of `VtCore::bg_scratch` between snapshots.
const MAX_BG_SCRATCH_CAP: usize = 256;
/// Maximum retained capacity of `VtCore::text_scratch` between snapshots.
const MAX_TEXT_SCRATCH_CAP: usize = 4096;
/// Maximum retained capacity of `VtCore::grapheme_overflow` between snapshots.
const MAX_GRAPHEME_SCRATCH_CAP: usize = 4096;

struct RowScratch<'a> {
    cells: &'a mut Vec<RenderedCell>,
    bg_spans: &'a mut Vec<BgSpan>,
    text: &'a mut String,
    grapheme_overflow: &'a mut Vec<u8>,
}

struct ExtractedMeta {
    content_hash: u64,
    wrapped: bool,
    ascii_1to1: bool,
    has_hyperlinks: bool,
}

/// SipHash-backed OSC 8 URI table; indexing defers until a freshly extracted cell is interned.
#[derive(Default)]
struct HyperlinkTable {
    uris: Vec<Arc<str>>,
    index: HashMap<Arc<str>, u32>,
    total_bytes: usize,
    indexed: bool,
}

impl HyperlinkTable {
    fn intern(&mut self, uri: &str, shared: Option<&Arc<str>>) -> Option<u32> {
        if shared.is_none() && !std::mem::replace(&mut self.indexed, true) {
            for (i, existing) in self.uris.iter().enumerate() {
                if let Ok(id) = u32::try_from(i) { self.index.insert(Arc::clone(existing), id); }
            }
        }
        if self.indexed && let Some(&id) = self.index.get(uri) { return Some(id); }
        let next = self.total_bytes.checked_add(uri.len())?;
        if self.uris.len() >= MAX_HYPERLINK_URIS || next > MAX_HYPERLINK_BYTES { return None; }
        let id = u32::try_from(self.uris.len()).ok()?;
        let arc: Arc<str> = shared.map_or_else(|| Arc::from(uri), Arc::clone);
        if self.indexed { self.index.insert(Arc::clone(&arc), id); }
        self.uris.push(arc);
        self.total_bytes = next;
        Some(id)
    }
}

/// Returns `true` if two viewport rows share a `RowId`, making shifted reuse ambiguous.
fn has_duplicate_row_id(rows: &[Arc<TerminalRow>]) -> bool {
    let mut seen: rune_core::HashMap<u128, ()> = rune_core::HashMap::default();
    rows.iter().any(|r| seen.insert(r.id, ()).is_some())
}

/// O(1) lookup of a row with `id` in the previous viewport slice: probes `row_idx` in place,
/// then `row_idx + scroll_delta` for scrolled viewports, latching `scroll_delta` lazily on the
/// first shifted row hit so subsequent rows avoid HashMap probes even while a selection is active.
#[inline]
fn find_prev_viewport_row<'a>(
    prev: &'a [Arc<TerminalRow>],
    row_idx: usize,
    id: u128,
    scroll_delta: &mut Option<isize>,
) -> Option<(usize, &'a Arc<TerminalRow>)> {
    if let Some(r) = prev.get(row_idx)
        && r.id == id
    {
        return Some((row_idx, r));
    }
    if let Some(delta) = *scroll_delta
        && let Some(shifted) = row_idx.checked_add_signed(delta)
        && let Some(r) = prev.get(shifted)
        && r.id == id
    {
        return Some((shifted, r));
    }
    if scroll_delta.is_none()
        && let Some(found) = prev.iter().position(|r| r.id == id)
    {
        *scroll_delta = Some(found as isize - row_idx as isize);
        return prev.get(found).map(|r| (found, r));
    }
    None
}

#[inline]
fn row_still_visible(
    screen_rows: &[Arc<TerminalRow>],
    prev_idx: usize,
    id: u128,
    scroll_delta: Option<isize>,
) -> bool {
    screen_rows.get(prev_idx).is_some_and(|r| r.id == id)
        || scroll_delta
            .and_then(|d| prev_idx.checked_add_signed(-d))
            .and_then(|j| screen_rows.get(j))
            .is_some_and(|r| r.id == id)
        || screen_rows.iter().any(|r| r.id == id)
}

impl VtCore {
    /// Updates `GhosttyRenderState` and produces an immutable [`TerminalSnapshot`].
    /// Clean rows (`dirty == false`), scroll-shifted viewport rows, and re-emitted identical rows
    /// reuse their existing `Arc<TerminalRow>` with zero redundant cloning.
    pub fn snapshot(&mut self) -> Arc<TerminalSnapshot> {
        let prev_scratch_caps = (
            self.cells_scratch.capacity(),
            self.bg_scratch.capacity(),
            self.text_scratch.capacity(),
            self.grapheme_overflow.capacity(),
        );
        let mut frame = self.render.update(&self.term);
        let meta = frame.meta();
        let term_meta = self.term.snapshot_meta();
        let scroll_only = self.snapshot_dirty == SnapshotDirty::Clean;
        let (mut hyperlinks_reusable, vt_written, can_shift_links) = match &self.last_hyperlinks {
            Some(cached) if cached.cols == meta.cols && cached.rows == meta.rows => (
                true,
                cached.written != self.written,
                cached.view.as_ref().is_some_and(|v| !v.truncated && !v.spans.is_empty()),
            ),
            _ => (false, true, false),
        };
        let mut reuse_links: Vec<(u16, u16)> = Vec::new();
        let mut any_hyperlinks = false;
        let default_fg = Rgb::from_ffi(meta.colors.foreground);
        let mut screen_rows: Vec<Arc<TerminalRow>> = Vec::with_capacity(usize::from(meta.rows));
        let mut scroll_delta: Option<isize> = None;

        let mut rows = frame.rows_iter();
        let mut row_idx = 0usize;
        let mut lru_dirty = false;
        while let Some(mut row) = rows.next_row() {
            let (id, row_dirty) = row.id_and_dirty();
            let prev_hit = find_prev_viewport_row(&self.last_viewport_rows, row_idx, id, &mut scroll_delta);
            let prev_row = prev_hit.map(|(_, r)| r);
            let reused = if !row_dirty || scroll_only {
                prev_row.cloned().or_else(|| {
                    (!self.has_selection)
                        .then(|| self.row_cache.get(&id).cloned())
                        .flatten()
                })
            } else {
                None
            };

            let arc_row = match reused {
                Some(r) => r,
                None => {
                    let extracted = extract_row(
                        &mut row,
                        meta.cols,
                        &meta.colors,
                        default_fg,
                        RowScratch {
                            cells: &mut self.cells_scratch,
                            bg_spans: &mut self.bg_scratch,
                            text: &mut self.text_scratch,
                            grapheme_overflow: &mut self.grapheme_overflow,
                        },
                    );
                    let existing = prev_row.or_else(|| {
                        (!self.has_selection)
                            .then(|| self.row_cache.get(&id))
                            .flatten()
                    });
                    if let Some(same) = existing.filter(|e| {
                        e.id == id
                            && e.content_hash == extracted.content_hash
                            && e.wrapped == extracted.wrapped
                            && e.ascii_1to1 == extracted.ascii_1to1
                            && e.has_hyperlinks == extracted.has_hyperlinks
                            && e.cells.as_ref() == self.cells_scratch.as_slice()
                            && e.bg_spans.as_ref() == self.bg_scratch.as_slice()
                            && e.text.as_ref() == self.text_scratch.as_str()
                    }) {
                        Arc::clone(same)
                    } else {
                        let arc = Arc::new(TerminalRow {
                            id,
                            content_hash: extracted.content_hash,
                            wrapped: extracted.wrapped,
                            ascii_1to1: extracted.ascii_1to1,
                            has_hyperlinks: extracted.has_hyperlinks,
                            cells: Box::from(self.cells_scratch.as_slice()),
                            bg_spans: Box::from(self.bg_scratch.as_slice()),
                            text: Box::from(self.text_scratch.as_str()),
                        });
                        if !self.has_selection {
                            if !term_meta.viewport_active {
                                cache_row(
                                    &mut self.row_cache,
                                    &mut self.row_lru,
                                    &mut self.row_cache_bytes,
                                    id,
                                    Arc::clone(&arc),
                                    ROW_CACHE_CAP,
                                );
                                self.cache_bytes_dirty = true;
                            } else if let Some(slot) = self.row_cache.get_mut(&id) {
                                self.row_cache_bytes = self
                                    .row_cache_bytes
                                    .saturating_sub(slot.estimated_bytes())
                                    .saturating_add(arc.estimated_bytes());
                                *slot = Arc::clone(&arc);
                                self.cache_bytes_dirty = true;
                            }
                        } else if let Some(removed) = self.row_cache.remove(&id) {
                            self.row_cache_bytes =
                                self.row_cache_bytes.saturating_sub(removed.estimated_bytes());
                            lru_dirty = true;
                        }
                        arc
                    }
                }
            };
            let curr_linked = arc_row.has_hyperlinks;
            any_hyperlinks |= curr_linked;
            if hyperlinks_reusable {
                // `extract_row` deduplicates `Arc<TerminalRow>` without hashing hyperlink URIs, so
                // an in-place overwrite with identical text/flags and a new OSC 8 URI reuses the
                // `Arc` while leaving `row_dirty == true`; require `!row_dirty` when VT bytes ran.
                let prev_linked = self.last_viewport_rows.get(row_idx).filter(|r| r.has_hyperlinks);
                hyperlinks_reusable = match (prev_linked, curr_linked) {
                    (None, false) => true,
                    (Some(prev), true) => prev.id == id && (!row_dirty || !vt_written),
                    _ => false,
                };
                if !hyperlinks_reusable && can_shift_links {
                    for (i, r) in screen_rows.iter().enumerate() {
                        if r.has_hyperlinks && let Ok(u) = u16::try_from(i) && u < meta.rows { reuse_links.push((u, u)); }
                    }
                }
            }
            if !hyperlinks_reusable && can_shift_links && curr_linked && (!row_dirty || !vt_written)
                && let Some((prev_idx, prev)) = prev_hit && prev.has_hyperlinks
                && let (Ok(new_u), Ok(prev_u)) = (u16::try_from(row_idx), u16::try_from(prev_idx))
                && new_u < meta.rows && prev_u < meta.rows
                && reuse_links.last().is_none_or(|&(_, p)| prev_u > p)
            {
                reuse_links.push((new_u, prev_u));
            }
            screen_rows.push(arc_row);
            row_idx += 1;
        }
        frame.clean();
        let can_reuse_shifted = !hyperlinks_reusable
            && screen_rows.len() == self.last_viewport_rows.len()
            && !reuse_links.is_empty()
            && !has_duplicate_row_id(&self.last_viewport_rows)
            && !has_duplicate_row_id(&screen_rows);
        if hyperlinks_reusable
            && self
                .last_viewport_rows
                .get(screen_rows.len()..)
                .is_some_and(|tail| tail.iter().any(|r| r.has_hyperlinks))
        {
            hyperlinks_reusable = false;
        }

        self.cells_scratch.clear();
        if self.cells_scratch.capacity() > MAX_CELLS_SCRATCH_CAP {
            self.cells_scratch.shrink_to(0);
        }
        self.bg_scratch.clear();
        if self.bg_scratch.capacity() > MAX_BG_SCRATCH_CAP {
            self.bg_scratch.shrink_to(0);
        }
        self.text_scratch.clear();
        if self.text_scratch.capacity() > MAX_TEXT_SCRATCH_CAP {
            self.text_scratch.shrink_to(0);
        }
        self.grapheme_overflow.clear();
        if self.grapheme_overflow.capacity() > MAX_GRAPHEME_SCRATCH_CAP {
            self.grapheme_overflow.shrink_to(0);
        }
        if (
            self.cells_scratch.capacity(),
            self.bg_scratch.capacity(),
            self.text_scratch.capacity(),
            self.grapheme_overflow.capacity(),
        ) != prev_scratch_caps
        {
            self.cache_bytes_dirty = true;
        }

        let cache_cap = if term_meta.viewport_active {
            ACTIVE_ROW_CACHE_CAP
        } else {
            ROW_CACHE_CAP
        };
        // Only promote displaced `last_viewport_rows` on pure scroll frames (`scroll_only`): when VT
        // output mutated the screen in the same batch (`!scroll_only`), a displaced row may have been
        // modified before scrolling off-screen, so skip promotion and drop any older cached copy.
        if scroll_only && !self.has_selection {
            for (prev_idx, prev) in self.last_viewport_rows.drain(..).enumerate() {
                if !row_still_visible(&screen_rows, prev_idx, prev.id, scroll_delta)
                    && !prev.bg_spans.iter().any(|s| s.selected)
                {
                    let id = prev.id;
                    cache_row(&mut self.row_cache, &mut self.row_lru, &mut self.row_cache_bytes, id, prev, cache_cap);
                    self.cache_bytes_dirty = true;
                }
            }
        } else if !scroll_only && !self.row_cache.is_empty() {
            for (prev_idx, prev) in self.last_viewport_rows.drain(..).enumerate() {
                if !row_still_visible(&screen_rows, prev_idx, prev.id, scroll_delta)
                    && let Some(removed) = self.row_cache.remove(&prev.id)
                {
                    self.row_cache_bytes =
                        self.row_cache_bytes.saturating_sub(removed.estimated_bytes());
                    lru_dirty = true;
                }
            }
        }
        if lru_dirty {
            self.row_lru.retain(|id| self.row_cache.contains_key(id));
            self.cache_bytes_dirty = true;
        }
        if evict_row_cache(&mut self.row_cache, &mut self.row_lru, &mut self.row_cache_bytes, cache_cap) {
            if term_meta.viewport_active && self.row_cache.capacity() > ACTIVE_ROW_CACHE_CAP * 2 {
                self.row_cache.shrink_to(ACTIVE_ROW_CACHE_CAP);
                self.row_lru.shrink_to(ACTIVE_ROW_CACHE_CAP);
            }
            self.cache_bytes_dirty = true;
        }

        self.last_viewport_rows.clone_from(&screen_rows);
        self.snapshot_dirty = SnapshotDirty::Clean;

        let find = self.find_view(meta.cols, meta.rows, term_meta.scrollbar.offset, term_meta.scrollbar.total);
        let marks = if self.marks.is_empty() {
            Vec::new()
        } else {
            screen_rows
                .iter()
                .enumerate()
                .filter_map(|(i, r)| {
                    self.marks
                        .on_row(r.id, r.content_hash)
                        .map(|m| (i as u16, m))
                })
                .collect()
        };
        let hyperlinks = if !any_hyperlinks {
            self.last_hyperlinks = None;
            None
        } else if hyperlinks_reusable
            && let Some(cached) = self.last_hyperlinks.as_mut()
        {
            cached.written = self.written;
            cached.view.as_ref().map(Arc::clone)
        } else {
            let prev_view = self.last_hyperlinks.as_ref()
                .filter(|_| can_reuse_shifted)
                .and_then(|c| c.view.as_deref().filter(|v| !v.truncated));
            let view = self.extract_hyperlinks(&screen_rows, meta.rows, prev_view, &reuse_links);
            self.last_hyperlinks = Some(CachedHyperlinks {
                cols: meta.cols,
                rows: meta.rows,
                written: self.written,
                view: view.as_ref().map(Arc::clone),
            });
            view
        };
        let cursor_color = if meta.colors.cursor_has_value {
            Rgb::from_ffi(meta.colors.cursor)
        } else {
            self.theme.cursor
        };

        Arc::new(TerminalSnapshot {
            cols: meta.cols,
            rows: meta.rows,
            screen_rows,
            cursor: CursorSnapshot {
                in_viewport: meta.cursor.viewport_has_value,
                col: meta.cursor.viewport_x,
                row: meta.cursor.viewport_y,
                wide_tail: meta.cursor.wide_tail,
                visible: meta.cursor.visible,
                blinking: meta.cursor.blinking,
                password_input: meta.cursor.password_input,
                shape: CursorShape::from_render_style(meta.cursor.visual_style),
            },
            scrollbar: ScrollbarSnapshot {
                total: term_meta.scrollbar.total,
                offset: term_meta.scrollbar.offset,
                len: term_meta.scrollbar.len,
                at_bottom: term_meta.viewport_active,
            },
            fg: default_fg,
            bg: Rgb::from_ffi(meta.colors.background),
            cursor_color,
            selection_alpha: self.theme.selection_alpha,
            alt_screen: term_meta.alt_screen,
            mouse_tracking: term_meta.mouse_tracking,
            mouse_motion: self.mode_enabled(GHOSTTY_MODE_ANY_MOUSE),
            mouse_sgr_pixels: self.mode_enabled(GHOSTTY_MODE_SGR_PIXELS_MOUSE),
            bracketed_paste: self.mode_enabled(GHOSTTY_MODE_BRACKETED_PASTE),
            focus_reporting: self.mode_enabled(GHOSTTY_MODE_FOCUS_EVENT),
            kitty_keyboard_flags: term_meta.kitty_flags,
            title: self.title.clone(),
            pwd: self.pwd.clone(),
            bell_count: self.cb().bell_count,
            find,
            marks,
            hyperlinks,
            written: self.written,
        })
    }

    /// Collects deduplicated, run-length-merged OSC 8 hyperlinks across the current viewport,
    /// shifting cached spans from untruncated `prev` for strictly increasing `(new, prev)` `reuse`
    /// pairs and querying `self.term` only for dirty or newly entering linked rows.
    fn extract_hyperlinks(
        &self,
        screen_rows: &[Arc<TerminalRow>],
        rows: u16,
        prev: Option<&HyperlinkView>,
        reuse: &[(u16, u16)],
    ) -> Option<Arc<HyperlinkView>> {
        let mut table = HyperlinkTable::default();
        // `u32::MAX` sentinel marks unmapped prior URI indices (`MAX_HYPERLINK_URIS << u32::MAX`).
        let mut remap: Vec<u32> = prev.map_or_else(Vec::new, |p| vec![u32::MAX; p.uris.len()]);
        let mut spans: Vec<HyperlinkSpan> = Vec::new();
        let mut buf: Vec<u8> = Vec::new();
        let (mut reuse_pos, mut cached_pos) = (0usize, 0usize);
        let mut truncated = false;

        'rows: for (row_idx, row) in screen_rows.iter().enumerate() {
            if !row.has_hyperlinks {
                continue;
            }
            let Ok(row_u16) = u16::try_from(row_idx) else {
                truncated = true;
                break;
            };
            if row_u16 >= rows {
                truncated = true;
                break;
            }
            if let Some(prev) = prev && let Some(&(nr, prev_row)) = reuse.get(reuse_pos) && nr == row_u16 {
                reuse_pos += 1;
                while let Some(s) = prev.spans.get(cached_pos) && s.row < prev_row { cached_pos += 1; }
                while let Some(s) = prev.spans.get(cached_pos) && s.row == prev_row {
                    cached_pos += 1;
                    if spans.len() >= MAX_HYPERLINK_SPANS { truncated = true; break 'rows; }
                    let Some(slot) = remap.get_mut(s.uri as usize) else { truncated = true; continue; };
                    if *slot == u32::MAX {
                        let Some(id) = prev.uris.get(s.uri as usize).and_then(|u| table.intern(u, Some(u)))
                        else { truncated = true; continue; };
                        *slot = id;
                    }
                    spans.push(HyperlinkSpan { row: row_u16, start: s.start, end: s.end, uri: *slot });
                }
                continue;
            }
            for (col_idx, cell) in row.cells.iter().enumerate() {
                if !cell.flags.contains(CellFlags::HYPERLINK) {
                    continue;
                }
                let Ok(col_u16) = u16::try_from(col_idx) else {
                    truncated = true;
                    break;
                };
                let uri = match self
                    .term
                    .grid_ref(GridPoint::Viewport { col: col_u16, row: row_u16 })
                    .map_or(HyperlinkRead::None, |r| r.hyperlink_uri_into(&mut buf))
                {
                    HyperlinkRead::None => continue,
                    HyperlinkRead::TooLong => {
                        truncated = true;
                        continue;
                    }
                    HyperlinkRead::Uri(u) => u,
                };
                if let Some(last) = spans.last_mut()
                    && last.row == row_u16
                    && last.end.checked_add(1) == Some(col_u16)
                    && &*table.uris[last.uri as usize] == uri
                {
                    last.end = col_u16;
                    continue;
                }
                if spans.len() >= MAX_HYPERLINK_SPANS {
                    truncated = true;
                    break 'rows;
                }
                let Some(uri_id) = table.intern(uri, None) else { truncated = true; continue; };
                spans.push(HyperlinkSpan { row: row_u16, start: col_u16, end: col_u16, uri: uri_id });
            }
        }

        if spans.is_empty() && !truncated {
            return None;
        }
        Some(Arc::new(HyperlinkView {
            uris: table.uris.into_boxed_slice(),
            spans: spans.into_boxed_slice(),
            truncated,
        }))
    }
}

fn evict_row_cache(
    row_cache: &mut rune_core::HashMap<u128, Arc<TerminalRow>>,
    row_lru: &mut VecDeque<u128>,
    row_cache_bytes: &mut usize,
    cap: usize,
) -> bool {
    let mut evicted_any = false;
    while row_lru.len() > cap {
        let Some(evicted) = row_lru.pop_front() else {
            break;
        };
        if let Some(removed) = row_cache.remove(&evicted) {
            *row_cache_bytes = row_cache_bytes.saturating_sub(removed.estimated_bytes());
        }
        evicted_any = true;
    }
    evicted_any
}

fn cache_row(
    row_cache: &mut rune_core::HashMap<u128, Arc<TerminalRow>>,
    row_lru: &mut VecDeque<u128>,
    row_cache_bytes: &mut usize,
    id: u128,
    row: Arc<TerminalRow>,
    cap: usize,
) {
    let added = row.estimated_bytes();
    match row_cache.entry(id) {
        Entry::Occupied(mut e) => {
            let prev = e.insert(row);
            *row_cache_bytes = row_cache_bytes
                .saturating_sub(prev.estimated_bytes())
                .saturating_add(added);
        }
        Entry::Vacant(e) => {
            e.insert(row);
            *row_cache_bytes = row_cache_bytes.saturating_add(added);
            row_lru.push_back(id);
            evict_row_cache(row_cache, row_lru, row_cache_bytes, cap);
        }
    }
}

fn extract_row(
    row: &mut RowView<'_>,
    cols: u16,
    colors: &GhosttyRenderStateColors,
    default_fg: Rgb,
    scratch: RowScratch<'_>,
) -> ExtractedMeta {
    let (header, mut cell_cursor) = row.open_cells();
    let cols_usize = usize::from(cols);
    scratch.cells.clear();
    if scratch.cells.capacity() < cols_usize {
        scratch.cells.reserve(cols_usize);
    }
    scratch.bg_spans.clear();
    scratch.text.clear();
    if scratch.text.capacity() < cols_usize {
        scratch.text.reserve(cols_usize);
    }
    let mut used_cells = 0usize;
    let mut used_text_len = 0usize;
    let mut ascii_1to1 = true;
    let mut has_hyperlinks = false;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, v: u64| {
        *h = (*h ^ v).wrapping_mul(0x0100_0000_01b3);
    };

    let default_bg = Rgb::from_ffi(colors.background);
    let (sel_start, sel_end) = header.selection.unwrap_or((u16::MAX, 0));
    let mut col = 0u16;
    while let Some(cell) = cell_cursor.next_cell() {
        let selected = col >= sel_start && col <= sel_end;
        let summary = cell.summary();

        let mut flags = CellFlags(0);
        let mut underline = UnderlineKind::None;
        let mut underline_color = None;

        if summary.wide_tag == GHOSTTY_CELL_WIDE_WIDE {
            flags.0 |= CellFlags::WIDE.0;
        } else if summary.wide_tag == GHOSTTY_CELL_WIDE_SPACER_TAIL
            || summary.wide_tag == GHOSTTY_CELL_WIDE_SPACER_HEAD
        {
            flags.0 |= CellFlags::WIDE_SPACER_TAIL.0;
        }
        if summary.has_hyperlink {
            flags.0 |= CellFlags::HYPERLINK.0;
            has_hyperlinks = true;
        }

        if summary.has_styling {
            let style = cell.style();
            if style.bold() {
                flags.0 |= CellFlags::BOLD.0;
            }
            if style.italic() {
                flags.0 |= CellFlags::ITALIC.0;
            }
            if style.faint() {
                flags.0 |= CellFlags::FAINT.0;
            }
            if style.blink() {
                flags.0 |= CellFlags::BLINK.0;
            }
            if style.inverse() {
                flags.0 |= CellFlags::INVERSE.0;
            }
            if style.invisible() {
                flags.0 |= CellFlags::INVISIBLE.0;
            }
            if style.strikethrough() {
                flags.0 |= CellFlags::STRIKETHROUGH.0;
            }
            if style.overline() {
                flags.0 |= CellFlags::OVERLINE.0;
            }
            underline = UnderlineKind::from_ffi(style.underline);
            underline_color = resolve_style_color(style.underline_color, colors);
        }

        let mut fg = summary.fg.map_or(default_fg, Rgb::from_ffi);
        let mut bg = summary.bg.map(Rgb::from_ffi);
        if flags.contains(CellFlags::INVERSE) {
            let resolved_bg = bg.unwrap_or(default_bg);
            bg = Some(fg);
            fg = resolved_bg;
        }

        // Inline `char` for single-scalar cells, or a slice into `text` for multi-codepoint clusters.
        let cell_text_start = scratch.text.len();
        let grapheme = if summary.grapheme_len > 0 && !flags.contains(CellFlags::WIDE_SPACER_TAIL) {
            let mut small = [0u8; 15];
            let s = cell.grapheme_utf8(&mut small, scratch.grapheme_overflow);
            for &b in s.as_bytes() {
                mix(&mut hash, u64::from(b));
            }
            scratch.text.push_str(s);
            Grapheme::from_row_slice(s, cell_text_start, s.len())
        } else {
            if !flags.contains(CellFlags::WIDE_SPACER_TAIL) {
                scratch.text.push(' ');
                mix(&mut hash, 0x20);
            }
            Grapheme::EMPTY
        };
        let width = if flags.contains(CellFlags::WIDE) {
            2
        } else if flags.contains(CellFlags::WIDE_SPACER_TAIL) {
            0
        } else {
            1
        };
        if ascii_1to1 {
            let cell_ok = !flags.contains(CellFlags::WIDE)
                && !flags.contains(CellFlags::WIDE_SPACER_TAIL)
                && width == 1
                && grapheme.slice_range().is_none()
                && scratch.text.len() == cell_text_start + 1
                && scratch.text.as_bytes()[cell_text_start].is_ascii()
                && (!grapheme.is_empty() || scratch.text.as_bytes()[cell_text_start] == b' ');
            if !cell_ok {
                ascii_1to1 = false;
            }
        }

        mix(
            &mut hash,
            (u64::from(fg.r) << 40)
                | (u64::from(fg.g) << 32)
                | (u64::from(fg.b) << 24)
                | (u64::from(flags.0) << 8)
                | (u64::from(underline as u8) << 2)
                | u64::from(selected),
        );
        if let Some(b) = bg {
            mix(
                &mut hash,
                (u64::from(b.r) << 16) | (u64::from(b.g) << 8) | u64::from(b.b),
            );
        }
        if let Some(uc) = underline_color {
            mix(
                &mut hash,
                0x100_0000 | (u64::from(uc.r) << 16) | (u64::from(uc.g) << 8) | u64::from(uc.b),
            );
        }

        let next_col = col.saturating_add(1);
        if bg.is_some() || selected {
            match scratch.bg_spans.last_mut() {
                Some(last)
                    if last.end_col == col && last.color == bg && last.selected == selected =>
                {
                    last.end_col = next_col;
                }
                _ => scratch.bg_spans.push(BgSpan {
                    start_col: col,
                    end_col: next_col,
                    color: bg,
                    selected,
                }),
            }
        }

        scratch.cells.push(RenderedCell {
            grapheme,
            underline_color,
            flags,
            fg,
            width,
            underline,
            selected,
        });
        let is_default_blank = (grapheme.is_empty() || grapheme.single_char() == Some(' '))
            && fg == default_fg
            && bg.is_none()
            && !selected
            && flags.0 == 0
            && underline == UnderlineKind::None
            && underline_color.is_none();
        if !is_default_blank {
            used_cells = scratch.cells.len();
            used_text_len = scratch.text.len();
        }
        col = next_col;
    }

    scratch.cells.truncate(used_cells);
    scratch.text.truncate(used_text_len);
    let ascii_1to1 = ascii_1to1 && scratch.text.len() == scratch.cells.len();

    mix(&mut hash, u64::from(header.wrapped));

    ExtractedMeta {
        content_hash: hash,
        wrapped: header.wrapped,
        ascii_1to1,
        has_hyperlinks,
    }
}

fn resolve_style_color(c: StyleColor, colors: &GhosttyRenderStateColors) -> Option<Rgb> {
    match c {
        StyleColor::Rgb(rgb) => Some(Rgb::from_ffi(rgb)),
        StyleColor::Palette(idx) => Some(Rgb::from_ffi(colors.palette[usize::from(idx)])),
        StyleColor::None => None,
    }
}
