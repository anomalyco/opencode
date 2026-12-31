//! Safe headless `libghostty-vt` emulator (`VtCore`): lifecycle, VT byte feeding, resize reflow,
//! and scrollback. Selection lives in `selection.rs`; input encoding in `input.rs`; render
//! extraction in `render_extract.rs`; raw C FFI ownership lives inside private `ghostty`.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::sync::Arc;

use crate::compress::StepOutcome;
use crate::ffi::{
    GHOSTTY_MODE_COLOR_SCHEME_REPORT, GHOSTTY_MODE_DECLRMM, GHOSTTY_MODE_DECOM, GhosttyMode,
    GhosttySizeReportSize,
};
use crate::ghostty::encode::{KeyEncoder, MouseEncoder};
use crate::ghostty::render::RenderScratch;
use crate::ghostty::{self, CallbackState, OwnedTerminal, TerminalString};
use crate::theme::TerminalTheme;
use crate::types::{BgSpan, FindHit, FindView, GridPoint, HyperlinkView, RenderedCell, ScrollOp, TerminalRow, VtEvent};

/// Standard `libghostty-vt` page size (`Page.layout(std_capacity).total_size` = 392 KiB).
const GHOSTTY_STD_PAGE_BYTES: usize = 392 * 1024;

/// Explicit cache-validity state since the previous [`VtCore::snapshot`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SnapshotDirty {
    /// Only viewport scrolling may have moved rows since the last snapshot; cached rows stay valid.
    Clean,
    /// Terminal output, theme, resize, selection, or search changed since the last snapshot.
    Dirty,
}

#[derive(Clone, Copy)]
struct ClearAnchor {
    cursor_y: u16,
    rows: u16,
    keep_from: u16,
    erase_from: u16,
}

/// Cached viewport [`HyperlinkView`] matching the linked rows in [`VtCore::last_viewport_rows`]
/// at `(cols, rows)` and [`VtCore::written`].
pub(crate) struct CachedHyperlinks {
    pub(crate) cols: u16,
    pub(crate) rows: u16,
    pub(crate) written: u64,
    pub(crate) view: Option<Arc<HyperlinkView>>,
}

/// Cache key for [`CachedFind`] covering terminal output, search state, layout, and scroll window.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct FindCacheKey {
    pub(crate) written: u64,
    pub(crate) search_gen: u64,
    pub(crate) grid_gen: u64,
    pub(crate) cols: u16,
    pub(crate) rows: u16,
    pub(crate) scroll_offset: u64,
    pub(crate) scroll_total: u64,
}

/// Cached viewport [`FindView`] matching [`FindCacheKey`].
pub(crate) struct CachedFind {
    pub(crate) key: FindCacheKey,
    pub(crate) view: FindView,
}

/// Computes `GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES` to retain ~`scrollback_lines` (official
/// OpenCode: `scrollback: 10_000` in `packages/gui-plugins/src/terminal/terminal.tsx`) at the
/// terminal's column width instead of a flat 2,048 B/line ceiling (~20 MiB even at 80-120 cols).
///
/// Ghostty packs each `Row` header and each `Cell` into 8 bytes (`src/terminal/page.zig`). Clamping
/// width to `80..=240` avoids pruning history during narrow splits while capping extreme widths at
/// ~20 MiB. Two standard pages of slack cover the active-boundary partial page and Ghostty's
/// `page_size + item_size > max_bytes` pruning rule (`PageList.zig`).
fn scrollback_max_bytes(scrollback_lines: usize, cols: u16, rows: u16) -> usize {
    if scrollback_lines == 0 {
        return 0;
    }
    let clamped_cols = usize::from(cols.clamp(80, 240));
    let row_bytes = 8 + 8 * clamped_cols;
    let total_rows = scrollback_lines.saturating_add(usize::from(rows.max(1)));
    let grid_bytes = total_rows.saturating_mul(row_bytes);
    grid_bytes
        .saturating_add(grid_bytes / 24)
        .saturating_add(GHOSTTY_STD_PAGE_BYTES * 2)
}

pub struct VtCore {
    // Field declaration order preserves child-before-parent teardown automatically on drop or
    // partial-init unwind: encoders and render scratch free first, then `OwnedTerminal` frees its
    // `search`, its `term`, and finally its pinned `CallbackState` box.
    pub(crate) mouse: MouseEncoder,
    pub(crate) key: KeyEncoder,
    pub(crate) render: RenderScratch,
    pub(crate) term: OwnedTerminal,
    pub(crate) theme: TerminalTheme,
    pub(crate) title: String,
    pub(crate) pwd: String,
    pub(crate) has_selection: bool,
    pub(crate) snapshot_dirty: SnapshotDirty,
    pub(crate) row_cache: rune_core::HashMap<u128, Arc<TerminalRow>>,
    pub(crate) row_cache_bytes: usize,
    pub(crate) row_lru: VecDeque<u128>,
    pub(crate) last_viewport_rows: Vec<Arc<TerminalRow>>,
    /// Reused across snapshots when no linked viewport row moved or changed; shared with the snapshot.
    pub(crate) last_hyperlinks: Option<CachedHyperlinks>,
    /// Reused across snapshots while search, output, layout, and viewport scroll position stay fixed.
    pub(crate) last_find: Option<CachedFind>,
    /// Reusable row-extraction scratch buffers (capped between snapshots and trimmed on idle).
    pub(crate) cells_scratch: Vec<RenderedCell>,
    pub(crate) bg_scratch: Vec<BgSpan>,
    pub(crate) text_scratch: String,
    /// Reusable UTF-8 spill buffer for multi-codepoint grapheme clusters (> 15 B).
    pub(crate) grapheme_overflow: Vec<u8>,
    /// Finished commands, from the shell's OSC 133 marks (`marks.rs`).
    pub(crate) marks: crate::marks::Marks,
    /// Configured scrollback target in physical lines (`TerminalConfig::scrollback_lines`).
    scrollback_lines: usize,
    /// Last `GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES` value applied to `self.term`.
    scrollback_max_bytes: usize,
    /// Bytes fed so far: a program's output, a restored screen, a clear.
    pub(crate) written: u64,
    /// Monotonic counter bumped on resize and screen clear to invalidate cached search runs.
    pub(crate) grid_gen: u64,
    /// True when `row_cache`, `title`, or `pwd` changed since `worker_cache_bytes` was last synced.
    pub(crate) cache_bytes_dirty: bool,
    /// True when the previous VT chunk ended with `ESC` (`0x1b`) so a split RIS (`\x1bc`) is caught.
    pending_esc: bool,
}

impl VtCore {
    pub fn new(
        cols: u16,
        rows: u16,
        scrollback_lines: usize,
        theme: TerminalTheme,
    ) -> Result<Self, String> {
        let (cols, rows) = (cols.max(1), rows.max(1));
        // Scrollback is capped by bytes only (no line cap): a line cap makes Ghostty free and
        // zero a page each time the oldest one ages out, which was 59% of feeding plain output
        // (69 MB/s against 306 MB/s with the byte cap alone); the byte cap reuses the page.
        // Scaled to the terminal's column width instead of flat 2,048 B/line so 80-120 col
        // panes retain ~10k lines (packages/gui-plugins/src/terminal/terminal.tsx) at 7-10 MiB
        // rather than 20 MiB (20-30k lines).
        let max_bytes = scrollback_max_bytes(scrollback_lines, cols, rows);
        let term = OwnedTerminal::new(cols, rows, theme.dark, max_bytes)?;
        let render = RenderScratch::new()?;
        let key = KeyEncoder::new()?;
        let mouse = MouseEncoder::new()?;

        let mut core = Self {
            mouse,
            key,
            render,
            term,
            theme: theme.clone(),
            title: String::new(),
            pwd: String::new(),
            has_selection: false,
            snapshot_dirty: SnapshotDirty::Dirty,
            row_cache: rune_core::HashMap::default(),
            row_cache_bytes: 0,
            row_lru: VecDeque::new(),
            last_viewport_rows: Vec::new(),
            last_hyperlinks: None,
            last_find: None,
            cells_scratch: Vec::new(),
            bg_scratch: Vec::new(),
            text_scratch: String::new(),
            grapheme_overflow: Vec::new(),
            marks: Default::default(),
            scrollback_lines,
            scrollback_max_bytes: max_bytes,
            written: 0,
            grid_gen: 0,
            cache_bytes_dirty: false,
            pending_esc: false,
        };
        core.apply_theme_colors(&theme);
        Ok(core)
    }

    pub(crate) fn cb(&self) -> &CallbackState {
        self.term.cb()
    }

    pub(crate) fn cb_mut(&mut self) -> &mut CallbackState {
        self.term.cb_mut()
    }

    fn apply_theme_colors(&mut self, theme: &TerminalTheme) {
        let palette = theme.full_palette_ffi();
        self.term.apply_theme_colors(
            theme.fg.to_ffi(),
            theme.bg.to_ffi(),
            theme.cursor.to_ffi(),
            &palette,
        );
    }

    pub fn set_theme(&mut self, theme: TerminalTheme) {
        let scheme_changed = self.theme.dark != theme.dark;
        self.cb_mut().dark_scheme = theme.dark;
        self.apply_theme_colors(&theme);
        self.theme = theme;
        self.snapshot_dirty = SnapshotDirty::Dirty;
        self.row_cache.clear();
        self.row_cache_bytes = 0;
        self.row_lru.clear();
        self.last_viewport_rows.clear();
        self.last_hyperlinks = None;
        self.cache_bytes_dirty = true;
        if scheme_changed
            && self.mode_enabled(GHOSTTY_MODE_COLOR_SCHEME_REPORT)
            && let Some(report) = self.color_scheme_report()
        {
            self.cb_mut().pty_writes.extend_from_slice(&report);
        }
    }

    pub fn color_scheme_report(&self) -> Option<Vec<u8>> {
        ghostty::color_scheme_report(self.theme.dark)
    }

    /// Feeds a program's output, stopping at each OSC 133 mark to note it where the cursor is.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.written += bytes.len() as u64;
        let mut rest = bytes;
        while let Some((end, body)) = self.marks.next(rest) {
            self.feed_vt(&rest[..end]);
            let body = body.as_bytes();
            let prompt_row = if body.first() == Some(&b'A') {
                self.cursor_row_id()
            } else {
                None
            };
            if self.marks.step(body, prompt_row) {
                self.cache_bytes_dirty = true;
            }
            rest = &rest[end..];
        }
        self.feed_vt(rest);
    }

    /// The emulator's id for the row the cursor is on, while it's in view.
    #[cold]
    #[inline(never)]
    fn cursor_row_id(&mut self) -> Option<u128> {
        let mut frame = self.render.update(&self.term);
        let cursor = frame.cursor();
        if !cursor.viewport_has_value {
            return None;
        }
        let target = u32::from(cursor.viewport_y);
        let mut rows = frame.rows_iter();
        let mut row_idx = 0u32;
        while let Some(row) = rows.next_row() {
            if row_idx == target {
                return Some(row.id_and_dirty().0);
            }
            row_idx = row_idx.saturating_add(1);
        }
        None
    }

    #[inline]
    fn contains_ris(&mut self, bytes: &[u8]) -> bool {
        let found = (self.pending_esc && bytes.first() == Some(&b'c'))
            || memchr::memmem::find(bytes, b"\x1bc").is_some();
        self.pending_esc = bytes.last() == Some(&0x1b);
        found
    }

    #[inline]
    fn feed_vt(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let ris = self.contains_ris(bytes);
        self.term.vt_write(bytes);
        if ris {
            self.mouse.reset();
        }
        self.snapshot_dirty = SnapshotDirty::Dirty;
        let cb = self.cb_mut();
        let title_dirty = std::mem::take(&mut cb.title_dirty);
        let pwd_dirty = std::mem::take(&mut cb.pwd_dirty);
        if title_dirty || pwd_dirty {
            self.sync_dirty_strings_cold(title_dirty, pwd_dirty);
        }
    }

    #[cold]
    #[inline(never)]
    fn sync_dirty_strings_cold(&mut self, title_dirty: bool, pwd_dirty: bool) {
        if title_dirty {
            self.title = self.term.query_string(TerminalString::Title);
            self.cache_bytes_dirty = true;
            let title = self.title.clone();
            self.cb_mut().events.push(VtEvent::TitleChanged(title));
        }
        if pwd_dirty {
            self.pwd = self.term.query_string(TerminalString::Pwd);
            self.cache_bytes_dirty = true;
            let pwd = self.pwd.clone();
            self.cb_mut().events.push(VtEvent::PwdChanged(pwd));
        }
    }

    pub fn take_pty_writes(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.cb_mut().pty_writes)
    }

    pub fn take_events(&mut self) -> Vec<VtEvent> {
        std::mem::take(&mut self.cb_mut().events)
    }

    pub fn render_held(&self) -> bool {
        self.cb().render_held
    }

    pub fn clear_render_hold(&mut self) {
        self.cb_mut().render_held = false;
    }

    pub fn resize(&mut self, cols: u16, rows: u16, cell_w_px: u32, cell_h_px: u32) {
        let (cols, rows, cw, ch) = (cols.max(1), rows.max(1), cell_w_px.max(1), cell_h_px.max(1));
        self.cb_mut().size = GhosttySizeReportSize {
            rows,
            columns: cols,
            cell_width: cw,
            cell_height: ch,
        };
        let new_max = scrollback_max_bytes(self.scrollback_lines, cols, rows);
        // Monotonic high-water: raise before reflow on widen, never lower on narrow so a transient
        // split-pane drag cannot permanently prune soft-wrapped lines (idle LZ4 compression keeps
        // cold pages shrunk regardless of width).
        if new_max > self.scrollback_max_bytes {
            self.scrollback_max_bytes = new_max;
            self.term.set_scrollback_max_bytes(new_max);
        }
        self.term.resize(cols, rows, cw, ch);
        self.mouse.reset();
        self.grid_gen = self.grid_gen.wrapping_add(1);
        self.snapshot_dirty = SnapshotDirty::Dirty;
        self.row_cache.clear();
        self.row_cache_bytes = 0;
        self.row_lru.clear();
        self.last_viewport_rows.clear();
        self.last_hyperlinks = None;
        self.last_find = None;
        self.cache_bytes_dirty = true;
    }

    /// Opaque activity token bumped by `libghostty-vt` when scrollback compression work changes.
    pub(crate) fn compression_activity(&self) -> u64 {
        self.term.compression_activity()
    }

    /// Performs one bounded incremental LZ4 compression step on cold off-screen scrollback pages.
    pub(crate) fn compress_incremental(&mut self) -> StepOutcome {
        self.term.compress_incremental()
    }

    /// Row IDs currently visible in the viewport (used to preserve surviving screen marks when
    /// `clear_screen` falls back to scrollback-only `ED 3`).
    #[cold]
    #[inline(never)]
    fn viewport_row_ids(&mut self) -> Vec<u128> {
        let mut frame = self.render.update(&self.term);
        let mut rows = frame.rows_iter();
        let mut ids = Vec::new();
        while let Some(row) = rows.next_row() {
            ids.push(row.id_and_dirty().0);
        }
        ids
    }

    /// Computes `(cursor_y, rows, keep_from, erase_from)` after snapping to the bottom of the
    /// primary screen: `keep_from` starts at the idle OSC 133 prompt row or the start of the
    /// cursor's soft-wrapped line (whichever is earlier), and `erase_from` starts after the last
    /// soft-wrapped continuation row of the cursor's line so editing an earlier wrapped row does
    /// not erase its continuations.
    #[cold]
    #[inline(never)]
    fn clear_anchor(&mut self) -> Option<ClearAnchor> {
        let prompt_id = self.marks.idle_prompt_row();
        let mut frame = self.render.update(&self.term);
        let meta = frame.meta();
        if !meta.cursor.viewport_has_value || meta.rows == 0 || meta.cursor.viewport_y >= meta.rows {
            return None;
        }
        let cursor_y = meta.cursor.viewport_y;
        let mut rows = frame.rows_iter();
        let mut row_idx = 0u16;
        let mut prompt_y = None;
        let mut wrap_start = 0u16;
        let mut erase_from = cursor_y.saturating_add(1);
        while row_idx < meta.rows
            && let Some(mut row) = rows.next_row()
        {
            if row_idx <= cursor_y
                && prompt_y.is_none()
                && let Some(target_id) = prompt_id
                && row.id_and_dirty().0 == target_id
            {
                prompt_y = Some(row_idx);
            }
            let wrapped = row.open_cells().0.wrapped;
            if row_idx < cursor_y {
                if !wrapped {
                    wrap_start = row_idx.saturating_add(1);
                }
            } else {
                if row_idx > cursor_y {
                    erase_from = row_idx.saturating_add(1);
                }
                if !wrapped {
                    break;
                }
            }
            row_idx = row_idx.saturating_add(1);
        }
        let keep_from = prompt_y.map_or(wrap_start, |py| py.min(wrap_start)).min(cursor_y);
        Some(ClearAnchor {
            cursor_y,
            rows: meta.rows,
            keep_from,
            erase_from: erase_from.min(meta.rows),
        })
    }

    /// Clears the visible primary screen (moving the active prompt or soft-wrapped cursor line to
    /// the top so shells keep their prompt and cursor column) and all scrollback (`ED 3`), resets
    /// the high-water scrollback byte cap back to the current pane size, and drops cleared OSC 133
    /// command marks. No-op on the alternate screen so full-screen programs remain intact.
    ///
    /// Falls back to scrollback-only `ED 3` when `DECOM` (`?6`) or `DECLRMM` (`?69`) is active.
    /// Pinned `libghostty-vt` v1.4.0 does not expose `DECSTBM` top/bottom margins, the saved
    /// cursor slot, SGR style, a `pending_wrap` setter, or VT parser ground-state inspection via
    /// `ghostty_terminal_get`: when shifting or erasing rows, `DECSC`/`DECRC` overwrites any
    /// app-saved cursor, a trailing `CUU` clears `pending_wrap` (preserved by `DECRC` when
    /// `keep_from == 0`), and a custom `DECSTBM` region with `DECOM`/`DECLRMM` off is not
    /// reset (since `CSI r` would jump the cursor to `(1, 1)` and discard the region).
    pub(crate) fn clear_screen(&mut self) {
        use std::fmt::Write as _;

        if self.term.is_alt_screen() {
            return;
        }
        if self.has_selection {
            self.select(crate::types::SelectionOp::Clear);
        }
        self.term.scroll_viewport(ScrollOp::Bottom);
        let margin_mode = self.term.mode_enabled(GHOSTTY_MODE_DECOM)
            || self.term.mode_enabled(GHOSTTY_MODE_DECLRMM);
        let mut cleared_viewport = false;
        let mut seq = String::with_capacity(48);
        if !margin_mode && let Some(anchor) = self.clear_anchor() {
            let erase_below = anchor.erase_from < anchor.rows;
            // Skip DECSC/DECRC entirely when already at row 0 with nothing below to erase so an
            // app's saved cursor and pending-wrap state stay untouched.
            if anchor.keep_from > 0 || erase_below {
                cleared_viewport = true;
                // Save cursor and SGR (`DECSC`), reset SGR so `SU` and `ED 0` fill with the
                // default background, shift `keep_from..` to row 0, erase strictly below the
                // cursor's wrapped line (keeping text right of the cursor and wrapped
                // continuations), then restore cursor and SGR (`DECRC`) and move up by the
                // number of scrolled rows.
                seq.push_str("\x1b7\x1b[m");
                if anchor.keep_from > 0 {
                    write!(&mut seq, "\x1b[{}S", anchor.keep_from).ok();
                }
                if erase_below {
                    if anchor.keep_from > 0 {
                        write!(&mut seq, "\x1b[{}A", anchor.keep_from).ok();
                    }
                    let step_down = anchor.erase_from.saturating_sub(anchor.cursor_y);
                    write!(&mut seq, "\x1b[{step_down}B\x1b[1G\x1b[0J").ok();
                }
                seq.push_str("\x1b8");
                if anchor.keep_from > 0 {
                    write!(&mut seq, "\x1b[{}A", anchor.keep_from).ok();
                }
            }
        }
        seq.push_str("\x1b[3J");
        // Feed via `feed_vt` to bypass the desktop OSC 133 scanner, not `libghostty-vt`'s active
        // VT parser (same as the prior `ED 3` clear): a split PTY escape sequence arriving
        // concurrently during active streaming output can still be interrupted by the injected ESC.
        self.written = self.written.saturating_add(seq.len() as u64);
        self.grid_gen = self.grid_gen.wrapping_add(1);
        self.feed_vt(seq.as_bytes());
        let size = self.cb().size;
        let target = scrollback_max_bytes(self.scrollback_lines, size.columns, size.rows);
        if target != self.scrollback_max_bytes {
            self.scrollback_max_bytes = target;
            self.term.set_scrollback_max_bytes(target);
        }
        if !self.marks.is_empty() {
            if cleared_viewport {
                self.marks.clear_history(&[]);
            } else {
                let visible_ids = self.viewport_row_ids();
                self.marks.clear_history(&visible_ids);
            }
        }
        self.last_viewport_rows.clear();
        self.trim_row_cache();
    }

    /// Whether off-screen `row_cache`, row-extraction scratch buffers, cached find state, search
    /// handles/scratch, or empty callback scratch queues hold reclaimable state.
    pub(crate) fn has_cached_rows(&self) -> bool {
        let cb = self.cb();
        !self.row_cache.is_empty()
            || !self.row_lru.is_empty()
            || self.cells_scratch.capacity() > 0
            || self.bg_scratch.capacity() > 0
            || self.text_scratch.capacity() > 0
            || self.grapheme_overflow.capacity() > 0
            || self.last_find.is_some()
            || self.term.has_idle_search()
            || self.term.search_scratch_bytes() > 0
            || (cb.pty_writes.is_empty() && cb.pty_writes.capacity() > 0)
            || (cb.events.is_empty() && cb.events.capacity() > 0)
    }

    /// Releases off-screen cached `TerminalRow`s, the cached `HyperlinkView`, idle
    /// `GhosttySearch` handles, and empty scratch buffers while keeping `last_viewport_rows` intact
    /// so tab switches and live redraws stay instant.
    pub(crate) fn trim_row_cache(&mut self) {
        if !self.row_cache.is_empty() || self.row_cache.capacity() > 0 {
            self.row_cache.clear();
            self.row_cache.shrink_to(0);
            self.row_cache_bytes = 0;
        }
        if !self.row_lru.is_empty() || self.row_lru.capacity() > 0 {
            self.row_lru.clear();
            self.row_lru.shrink_to(0);
        }
        if !self.cells_scratch.is_empty() || self.cells_scratch.capacity() > 0 {
            self.cells_scratch.clear();
            self.cells_scratch.shrink_to(0);
        }
        if !self.bg_scratch.is_empty() || self.bg_scratch.capacity() > 0 {
            self.bg_scratch.clear();
            self.bg_scratch.shrink_to(0);
        }
        if !self.text_scratch.is_empty() || self.text_scratch.capacity() > 0 {
            self.text_scratch.clear();
            self.text_scratch.shrink_to(0);
        }
        if !self.grapheme_overflow.is_empty() || self.grapheme_overflow.capacity() > 0 {
            self.grapheme_overflow.clear();
            self.grapheme_overflow.shrink_to(0);
        }
        if self.last_viewport_rows.capacity() > self.last_viewport_rows.len().saturating_mul(2) {
            self.last_viewport_rows.shrink_to_fit();
        }
        self.last_hyperlinks = None;
        self.last_find = None;
        self.term.release_idle_search();
        self.term.trim_search_scratch();
        self.cb_mut().trim_idle();
        self.cache_bytes_dirty = true;
    }

    /// Publishes updated off-screen cache bytes to `shared` only when cache state changed.
    pub(crate) fn sync_cache_bytes(&mut self, shared: &crate::pty::SharedState) {
        if std::mem::take(&mut self.cache_bytes_dirty) {
            shared
                .worker_cache_bytes
                .store(self.cached_row_bytes(), std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Approximate off-screen heap bytes held by `VtCore`'s row cache and metadata strings,
    /// excluding rows already shared with `last_viewport_rows` (counted by `TerminalSnapshot`).
    pub(crate) fn cached_row_bytes(&self) -> usize {
        let mut total = self
            .title
            .capacity()
            .saturating_add(self.pwd.capacity())
            .saturating_add(self.marks.estimated_bytes())
            .saturating_add(self.cb().estimated_bytes());
        total = total.saturating_add(
            self.row_cache
                .capacity()
                .saturating_mul(std::mem::size_of::<(u128, Arc<TerminalRow>)>() + 8),
        );
        total = total.saturating_add(self.row_lru.capacity().saturating_mul(std::mem::size_of::<u128>()));
        total = total
            .saturating_add(
                self.last_viewport_rows
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Arc<TerminalRow>>()),
            )
            .saturating_add(
                self.cells_scratch
                    .capacity()
                    .saturating_mul(std::mem::size_of::<RenderedCell>()),
            )
            .saturating_add(
                self.bg_scratch
                    .capacity()
                    .saturating_mul(std::mem::size_of::<BgSpan>()),
            )
            .saturating_add(self.text_scratch.capacity())
            .saturating_add(self.grapheme_overflow.capacity())
            .saturating_add(self.last_find.as_ref().map_or(0, |cached| {
                cached
                    .view
                    .hits
                    .capacity()
                    .saturating_mul(std::mem::size_of::<FindHit>())
            }))
            .saturating_add(self.term.search_scratch_bytes());
        debug_assert_eq!(
            self.row_cache_bytes,
            self.row_cache
                .values()
                .map(|r| r.estimated_bytes())
                .fold(0, usize::saturating_add),
        );
        let shared = shared_row_bytes(&self.row_cache, &self.last_viewport_rows);
        total.saturating_add(self.row_cache_bytes.saturating_sub(shared))
    }

    pub fn scroll(&mut self, op: ScrollOp) {
        self.term.scroll_viewport(op);
    }

    pub fn hyperlink_at(&self, col: u16, row: u16) -> Option<String> {
        self.term
            .grid_ref(GridPoint::Viewport { col, row })?
            .hyperlink_uri()
    }

    pub fn mode_enabled(&self, mode: GhosttyMode) -> bool {
        self.term.mode_enabled(mode)
    }

    pub(crate) fn reset_mouse(&mut self) {
        self.mouse.reset();
    }
}

fn shared_row_bytes(
    map: &rune_core::HashMap<u128, Arc<TerminalRow>>,
    rows: &[Arc<TerminalRow>],
) -> usize {
    if map.is_empty() || rows.is_empty() {
        return 0;
    }
    let mut shared = 0usize;
    let mut first: Option<u128> = None;
    let mut seen: Option<rune_core::HashMap<u128, ()>> = None;
    for row in rows {
        let Some(cached) = map.get(&row.id) else {
            continue;
        };
        if !Arc::ptr_eq(cached, row) {
            continue;
        }
        let fresh = if let Some(set) = seen.as_mut() {
            set.insert(row.id, ()).is_none()
        } else if let Some(prev) = first {
            if prev == row.id {
                false
            } else {
                let mut set: rune_core::HashMap<u128, ()> = rune_core::HashMap::default();
                set.reserve(rows.len());
                set.insert(prev, ());
                set.insert(row.id, ());
                seen = Some(set);
                true
            }
        } else {
            first = Some(row.id);
            true
        };
        if fresh {
            shared = shared.saturating_add(cached.estimated_bytes());
        }
    }
    shared
}
