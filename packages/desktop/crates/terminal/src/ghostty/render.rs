//! Lifetime-bound lending cursors over `GhosttyRenderState`, row iterators, and cell iterators.
//!
//! Each cursor borrows its parent exclusively (`RenderFrame` -> `RowCursor` -> `RowView` ->
//! `CellCursor` -> `CellView`), so advancing a row/cell iterator, cleaning the render state, or
//! mutating the owning terminal while an older view is alive is a compile-time borrow error.

use std::ffi::c_int;
use std::marker::PhantomData;

use super::{OwnedRaw, OwnedTerminal};
use crate::ffi::{self, *};

#[repr(C)]
#[derive(Clone, Copy)]
struct RowSelectionRaw {
    size: usize,
    start_x: u16,
    end_x: u16,
}

/// Reusable `libghostty-vt` render-state scratch handles owned by a single [`crate::VtCore`].
pub(crate) struct RenderScratch {
    // Declared child-before-parent for guaranteed teardown order on drop or unwind:
    row_cells: OwnedRaw,
    row_iter: OwnedRaw,
    state: OwnedRaw,
}

impl RenderScratch {
    pub(crate) fn new() -> Result<Self, String> {
        // SAFETY: Each `(new, free)` pair matches its `libghostty-vt` C ABI constructor and
        // destructor using the default (`NULL`) allocator; `?` drops earlier handles in reverse
        // order on partial failure.
        #[allow(unsafe_code)]
        let (state, row_iter, row_cells) = unsafe {
            let state = OwnedRaw::alloc(
                ffi::ghostty_render_state_new,
                ffi::ghostty_render_state_free,
                "render_state_new",
            )?;
            let row_iter = OwnedRaw::alloc(
                ffi::ghostty_render_state_row_iterator_new,
                ffi::ghostty_render_state_row_iterator_free,
                "row_iterator_new",
            )?;
            let row_cells = OwnedRaw::alloc(
                ffi::ghostty_render_state_row_cells_new,
                ffi::ghostty_render_state_row_cells_free,
                "row_cells_new",
            )?;
            (state, row_iter, row_cells)
        };
        Ok(Self {
            row_cells,
            row_iter,
            state,
        })
    }

    /// Synchronizes `GhosttyRenderState` from `term` and borrows both until the returned frame is
    /// dropped or cleaned.
    pub(crate) fn update<'a>(&'a mut self, term: &'a OwnedTerminal) -> RenderFrame<'a> {
        // SAFETY: `self.state` and `term` are live handles; `&mut self` grants exclusive access
        // to the render state while `&'a OwnedTerminal` prevents concurrent terminal mutation.
        #[allow(unsafe_code)]
        unsafe {
            let _ = ffi::ghostty_render_state_update(self.state.as_ptr(), term.as_ptr());
        }
        RenderFrame {
            scratch: self,
            _term: PhantomData,
        }
    }
}

/// Header values read once per updated render frame.
pub(crate) struct RenderFrameMeta {
    pub(crate) cols: u16,
    pub(crate) rows: u16,
    pub(crate) colors: GhosttyRenderStateColors,
    pub(crate) cursor: GhosttyRenderStateCursor,
}

/// Updated render state pinned to its source terminal borrow.
///
/// Dropping a `RenderFrame` intentionally does *not* call `ghostty_render_state_clean` so
/// lightweight probes (such as OSC 133 cursor-row lookups) preserve dirty flags for the next full
/// snapshot. Call [`RenderFrame::clean`] when finished extracting a snapshot.
pub(crate) struct RenderFrame<'a> {
    scratch: &'a mut RenderScratch,
    _term: PhantomData<&'a OwnedTerminal>,
}

impl RenderFrame<'_> {
    pub(crate) fn meta(&self) -> RenderFrameMeta {
        let mut cols: u16 = 0;
        let mut rows: u16 = 0;
        let mut colors = GhosttyRenderStateColors::default();
        let mut cursor = GhosttyRenderStateCursor::default();
        let state = self.scratch.state.as_ptr();
        // SAFETY: `state` is live and updated; `colors` and `cursor` have `size` initialized via
        // `Default`, and each out-pointer matches its key's C type.
        #[allow(unsafe_code)]
        unsafe {
            let _ = ffi::ghostty_render_state_get(
                state,
                GHOSTTY_RENDER_STATE_DATA_COLS,
                (&raw mut cols).cast(),
            );
            let _ = ffi::ghostty_render_state_get(
                state,
                GHOSTTY_RENDER_STATE_DATA_ROWS,
                (&raw mut rows).cast(),
            );
            let _ = ffi::ghostty_render_state_get(
                state,
                GHOSTTY_RENDER_STATE_DATA_COLORS,
                (&raw mut colors).cast(),
            );
            let _ = ffi::ghostty_render_state_get(
                state,
                GHOSTTY_RENDER_STATE_DATA_CURSOR,
                (&raw mut cursor).cast(),
            );
        }
        RenderFrameMeta {
            cols,
            rows,
            colors,
            cursor,
        }
    }

    pub(crate) fn cursor(&self) -> GhosttyRenderStateCursor {
        let mut cursor = GhosttyRenderStateCursor::default();
        // SAFETY: `self.scratch.state` is live and `cursor` has `size` initialized via `Default`.
        #[allow(unsafe_code)]
        unsafe {
            let _ = ffi::ghostty_render_state_get(
                self.scratch.state.as_ptr(),
                GHOSTTY_RENDER_STATE_DATA_CURSOR,
                (&raw mut cursor).cast(),
            );
        }
        cursor
    }

    /// Populates the reusable row iterator and borrows `self` exclusively until dropped.
    pub(crate) fn rows_iter(&mut self) -> RowCursor<'_> {
        let orig_iter = self.scratch.row_iter.as_ptr();
        let mut iter_ptr = orig_iter;
        // SAFETY: `self.scratch.state` and `iter_ptr` are live pre-allocated handles (Ghostty
        // populates a non-null iterator in place without reassigning the slot); `&mut self`
        // forbids updating or cleaning `state` while the returned `RowCursor` lives.
        #[allow(unsafe_code)]
        let rc = unsafe {
            ffi::ghostty_render_state_get(
                self.scratch.state.as_ptr(),
                GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR,
                (&raw mut iter_ptr).cast(),
            )
        };
        RowCursor {
            scratch: self.scratch,
            ready: rc == GHOSTTY_SUCCESS && iter_ptr == orig_iter,
        }
    }

    /// Marks the render state clean and ends the frame borrow.
    pub(crate) fn clean(self) {
        // SAFETY: `self.scratch.state` is live and no row/cell cursor borrows it (`self` moved).
        #[allow(unsafe_code)]
        unsafe {
            let _ = ffi::ghostty_render_state_clean(self.scratch.state.as_ptr());
        }
    }
}

/// Lending cursor over the rows of an active [`RenderFrame`].
pub(crate) struct RowCursor<'a> {
    scratch: &'a mut RenderScratch,
    ready: bool,
}

impl RowCursor<'_> {
    /// Advances to the next viewport row. The returned [`RowView`] borrows `&mut self`, so calling
    /// `next_row` again is forbidden until the current row (and any [`CellCursor`]) is dropped.
    #[inline]
    pub(crate) fn next_row(&mut self) -> Option<RowView<'_>> {
        if !self.ready {
            return None;
        }
        // SAFETY: `self.scratch.row_iter` was populated by `RenderFrame::rows_iter` with no
        // intervening render-state update or clean.
        #[allow(unsafe_code)]
        let has_row =
            unsafe { ffi::ghostty_render_state_row_iterator_next(self.scratch.row_iter.as_ptr()) };
        if has_row {
            Some(RowView {
                scratch: self.scratch,
            })
        } else {
            self.ready = false;
            None
        }
    }
}

/// Row-level metadata captured when opening a row's cells.
pub(crate) struct RowHeader {
    pub(crate) wrapped: bool,
    pub(crate) selection: Option<(u16, u16)>,
}

/// Borrowed view of the current row positioned by [`RowCursor::next_row`].
pub(crate) struct RowView<'a> {
    scratch: &'a mut RenderScratch,
}

impl RowView<'_> {
    #[inline]
    pub(crate) fn id_and_dirty(&self) -> (u128, bool) {
        let mut row_id = GhosttyRenderStateRowId::default();
        let mut dirty: u8 = 1;
        let iter = self.scratch.row_iter.as_ptr();
        // SAFETY: `RowView` exists only after `ghostty_render_state_row_iterator_next` returned
        // `true`; `dirty` receives C's `bool` byte into `u8` to prevent invalid-`bool` UB.
        #[allow(unsafe_code)]
        unsafe {
            let _ = ffi::ghostty_render_state_row_get(
                iter,
                GHOSTTY_RENDER_STATE_ROW_DATA_ID,
                (&raw mut row_id).cast(),
            );
            let _ = ffi::ghostty_render_state_row_get(
                iter,
                GHOSTTY_RENDER_STATE_ROW_DATA_DIRTY,
                (&raw mut dirty).cast(),
            );
        }
        (row_id.as_u128(), dirty != 0)
    }

    /// Reads row header metadata and opens a lending [`CellCursor`] borrowing this row.
    pub(crate) fn open_cells(&mut self) -> (RowHeader, CellCursor<'_>) {
        let mut raw_row: GhosttyRow = 0;
        let mut wrapped: u8 = 0;
        let mut sel_raw = RowSelectionRaw {
            size: std::mem::size_of::<RowSelectionRaw>(),
            start_x: 0,
            end_x: 0,
        };
        let iter = self.scratch.row_iter.as_ptr();
        let orig_cells = self.scratch.row_cells.as_ptr();
        let mut cells_ptr = orig_cells;
        // SAFETY: `RowView` guarantees `iter` is positioned on a live row of the active render
        // state, `cells_ptr` is a live pre-allocated handle populated in place by Ghostty,
        // `sel_raw.size` is initialized, and `wrapped` receives C's `bool` byte into `u8`.
        #[allow(unsafe_code)]
        let (cells_rc, has_sel) = unsafe {
            if ffi::ghostty_render_state_row_get(
                iter,
                GHOSTTY_RENDER_STATE_ROW_DATA_RAW,
                (&raw mut raw_row).cast(),
            ) == GHOSTTY_SUCCESS
            {
                let _ = ffi::ghostty_row_get(
                    raw_row,
                    GHOSTTY_ROW_DATA_WRAP,
                    (&raw mut wrapped).cast(),
                );
            }
            let cells_rc = ffi::ghostty_render_state_row_get(
                iter,
                GHOSTTY_RENDER_STATE_ROW_DATA_CELLS,
                (&raw mut cells_ptr).cast(),
            );
            let has_sel = ffi::ghostty_render_state_row_get(
                iter,
                GHOSTTY_RENDER_STATE_ROW_DATA_SELECTION,
                (&raw mut sel_raw).cast(),
            ) == GHOSTTY_SUCCESS;
            (cells_rc, has_sel)
        };
        (
            RowHeader {
                wrapped: wrapped != 0,
                selection: has_sel.then_some((sel_raw.start_x, sel_raw.end_x)),
            },
            CellCursor {
                cells: &mut self.scratch.row_cells,
                ready: cells_rc == GHOSTTY_SUCCESS && cells_ptr == orig_cells,
            },
        )
    }
}

/// Lending cursor over the cells of a [`RowView`].
pub(crate) struct CellCursor<'a> {
    cells: &'a mut OwnedRaw,
    ready: bool,
}

impl CellCursor<'_> {
    #[inline]
    pub(crate) fn next_cell(&mut self) -> Option<CellView<'_>> {
        if !self.ready {
            return None;
        }
        // SAFETY: `self.cells` was populated by `RowView::open_cells` for the active row with no
        // intervening row advance or render-state update.
        #[allow(unsafe_code)]
        let has_cell = unsafe { ffi::ghostty_render_state_row_cells_next(self.cells.as_ptr()) };
        if has_cell {
            Some(CellView { cells: self.cells })
        } else {
            self.ready = false;
            None
        }
    }
}

/// Fast-path scalar summary of a rendered cell.
pub(crate) struct CellRawSummary {
    pub(crate) wide_tag: c_int,
    pub(crate) has_hyperlink: bool,
    pub(crate) grapheme_len: u32,
    pub(crate) has_styling: bool,
    pub(crate) bg: Option<GhosttyColorRgb>,
    pub(crate) fg: Option<GhosttyColorRgb>,
}

/// Safe decoded form of a tagged `GhosttyStyleColor` union returned by `libghostty-vt`.
#[derive(Clone, Copy)]
pub(crate) enum StyleColor {
    None,
    Palette(u8),
    Rgb(GhosttyColorRgb),
}

/// Safe decoded form of `GhosttyStyle` (never exposes raw C union fields to callers).
#[derive(Clone, Copy)]
pub(crate) struct DecodedStyle {
    pub(crate) underline: c_int,
    pub(crate) underline_color: StyleColor,
    pub(crate) flags: u8,
}

impl DecodedStyle {
    pub(crate) const BOLD: u8 = 1 << 0;
    pub(crate) const ITALIC: u8 = 1 << 1;
    pub(crate) const FAINT: u8 = 1 << 2;
    pub(crate) const BLINK: u8 = 1 << 3;
    pub(crate) const INVERSE: u8 = 1 << 4;
    pub(crate) const INVISIBLE: u8 = 1 << 5;
    pub(crate) const STRIKETHROUGH: u8 = 1 << 6;
    pub(crate) const OVERLINE: u8 = 1 << 7;

    #[inline]
    pub(crate) const fn bold(self) -> bool {
        self.flags & Self::BOLD != 0
    }

    #[inline]
    pub(crate) const fn italic(self) -> bool {
        self.flags & Self::ITALIC != 0
    }

    #[inline]
    pub(crate) const fn faint(self) -> bool {
        self.flags & Self::FAINT != 0
    }

    #[inline]
    pub(crate) const fn blink(self) -> bool {
        self.flags & Self::BLINK != 0
    }

    #[inline]
    pub(crate) const fn inverse(self) -> bool {
        self.flags & Self::INVERSE != 0
    }

    #[inline]
    pub(crate) const fn invisible(self) -> bool {
        self.flags & Self::INVISIBLE != 0
    }

    #[inline]
    pub(crate) const fn strikethrough(self) -> bool {
        self.flags & Self::STRIKETHROUGH != 0
    }

    #[inline]
    pub(crate) const fn overline(self) -> bool {
        self.flags & Self::OVERLINE != 0
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<DecodedStyle>() <= 12);

/// Borrowed view of the current cell positioned by [`CellCursor::next_cell`].
pub(crate) struct CellView<'a> {
    cells: &'a OwnedRaw,
}

impl CellView<'_> {
    #[inline]
    pub(crate) fn summary(&self) -> CellRawSummary {
        let mut raw_cell: GhosttyCell = 0;
        let mut wide_tag: c_int = GHOSTTY_CELL_WIDE_NARROW;
        let mut has_hyperlink: u8 = 0;
        let mut grapheme_len: u32 = 0;
        let mut has_styling: u8 = 0;
        let mut bg_rgb = GhosttyColorRgb::default();
        let mut fg_rgb = GhosttyColorRgb::default();
        let cells = self.cells.as_ptr();
        // SAFETY: `CellView` exists only while `cells` is positioned on a cell (`next` returned
        // `true`); C `bool*` out-parameters write into `u8` slots to prevent invalid-`bool` UB.
        #[allow(unsafe_code)]
        let (has_bg, has_fg) = unsafe {
            if ffi::ghostty_render_state_row_cells_get(
                cells,
                GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_RAW,
                (&raw mut raw_cell).cast(),
            ) == GHOSTTY_SUCCESS
            {
                let _ = ffi::ghostty_cell_get(
                    raw_cell,
                    GHOSTTY_CELL_DATA_WIDE,
                    (&raw mut wide_tag).cast(),
                );
                let _ = ffi::ghostty_cell_get(
                    raw_cell,
                    GHOSTTY_CELL_DATA_HAS_HYPERLINK,
                    (&raw mut has_hyperlink).cast(),
                );
            }
            let _ = ffi::ghostty_render_state_row_cells_get(
                cells,
                GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_LEN,
                (&raw mut grapheme_len).cast(),
            );
            let _ = ffi::ghostty_render_state_row_cells_get(
                cells,
                GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_HAS_STYLING,
                (&raw mut has_styling).cast(),
            );
            let hb = ffi::ghostty_render_state_row_cells_get(
                cells,
                GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_BG_COLOR,
                (&raw mut bg_rgb).cast(),
            ) == GHOSTTY_SUCCESS;
            let hf = ffi::ghostty_render_state_row_cells_get(
                cells,
                GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_FG_COLOR,
                (&raw mut fg_rgb).cast(),
            ) == GHOSTTY_SUCCESS;
            (hb, hf)
        };
        CellRawSummary {
            wide_tag,
            has_hyperlink: has_hyperlink != 0,
            grapheme_len,
            has_styling: has_styling != 0,
            bg: has_bg.then_some(bg_rgb),
            fg: has_fg.then_some(fg_rgb),
        }
    }

    #[inline]
    pub(crate) fn style(&self) -> DecodedStyle {
        let mut style = GhosttyStyle::default();
        // SAFETY: `CellView` guarantees `self.cells` is positioned on a cell; `style` has `size`
        // and all union `_padding` bytes zero-initialized via `Default`; after C populates `style`,
        // `underline_color.tag` selects the active POD union variant (`rgb` or `palette`).
        #[allow(unsafe_code)]
        let underline_color = unsafe {
            let _ = ffi::ghostty_render_state_row_cells_get(
                self.cells.as_ptr(),
                GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE,
                (&raw mut style).cast(),
            );
            match style.underline_color.tag {
                GHOSTTY_STYLE_COLOR_RGB => StyleColor::Rgb(style.underline_color.value.rgb),
                GHOSTTY_STYLE_COLOR_PALETTE => {
                    StyleColor::Palette(style.underline_color.value.palette)
                }
                _ => StyleColor::None,
            }
        };
        let mut flags = 0u8;
        if style.bold {
            flags |= DecodedStyle::BOLD;
        }
        if style.italic {
            flags |= DecodedStyle::ITALIC;
        }
        if style.faint {
            flags |= DecodedStyle::FAINT;
        }
        if style.blink {
            flags |= DecodedStyle::BLINK;
        }
        if style.inverse {
            flags |= DecodedStyle::INVERSE;
        }
        if style.invisible {
            flags |= DecodedStyle::INVISIBLE;
        }
        if style.strikethrough {
            flags |= DecodedStyle::STRIKETHROUGH;
        }
        if style.overline {
            flags |= DecodedStyle::OVERLINE;
        }
        DecodedStyle {
            underline: style.underline,
            underline_color,
            flags,
        }
    }

    /// Reads the cell's UTF-8 grapheme cluster into caller-provided stack storage (`small`),
    /// spilling into the reusable `overflow` buffer only when a cluster exceeds 15 bytes.
    #[inline]
    pub(crate) fn grapheme_utf8<'b>(
        &self,
        small: &'b mut [u8; 15],
        overflow: &'b mut Vec<u8>,
    ) -> &'b str {
        let (rc, len) = self.read_grapheme_into(small.as_mut_slice());
        if rc == GHOSTTY_SUCCESS {
            let n = len.min(small.len());
            return std::str::from_utf8(&small[..n]).unwrap_or_default();
        }
        if rc == GHOSTTY_OUT_OF_SPACE && len > 0 {
            overflow.resize(len, 0);
            let (rc2, len2) = self.read_grapheme_into(overflow.as_mut_slice());
            if rc2 == GHOSTTY_SUCCESS {
                let n = len2.min(overflow.len());
                return std::str::from_utf8(&overflow[..n]).unwrap_or_default();
            }
        }
        ""
    }

    #[inline]
    fn read_grapheme_into(&self, dst: &mut [u8]) -> (GhosttyResult, usize) {
        let mut buf = GhosttyBuffer {
            ptr: dst.as_mut_ptr(),
            cap: dst.len(),
            len: 0,
        };
        // SAFETY: `CellView` guarantees `self.cells` is positioned on a cell and `buf.ptr` points
        // to `buf.cap` writable bytes inside `dst`.
        #[allow(unsafe_code)]
        let rc = unsafe {
            ffi::ghostty_render_state_row_cells_get(
                self.cells.as_ptr(),
                GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8,
                (&raw mut buf).cast(),
            )
        };
        (rc, buf.len)
    }
}
