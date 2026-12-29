//! Lifetime-bound untracked grid/selection views ([`GridRef`], [`SelectionRef`]), C-allocated
//! byte buffers ([`GhosttyAllocBuf`]), selection mutations, and ephemeral terminal formatters
//! (`OwnedFormatter`) tied to `&'term OwnedTerminal`.

use std::marker::PhantomData;
use std::ptr::NonNull;

use super::{OwnedRaw, OwnedTerminal};
use crate::ffi::{self, *};
use crate::types::GridPoint;

/// Converts the closed [`GridPoint`] enum into a tagged C `GhosttyPoint` so no invalid tag
/// discriminant can cross into `libghostty-vt` (`ReleaseFast`).
#[inline]
fn grid_point_to_ffi(point: GridPoint) -> GhosttyPoint {
    match point {
        GridPoint::Viewport { col, row } => {
            GhosttyPoint::new(GHOSTTY_POINT_TAG_VIEWPORT, col, u32::from(row))
        }
        GridPoint::Screen { col, row } => GhosttyPoint::new(GHOSTTY_POINT_TAG_SCREEN, col, row),
        GridPoint::Active { col, row } => {
            GhosttyPoint::new(GHOSTTY_POINT_TAG_ACTIVE, col, u32::from(row))
        }
    }
}

/// Owned byte allocation produced by a `libghostty-vt` `*_alloc` API using the default (`NULL`)
/// allocator, released once on drop via `ghostty_free(NULL, ptr, len)`.
pub(crate) struct GhosttyAllocBuf {
    ptr: NonNull<u8>,
    len: usize,
}

impl GhosttyAllocBuf {
    pub(crate) fn as_bytes(&self) -> &[u8] {
        if self.len == 0 || self.len > isize::MAX as usize {
            return &[];
        }
        // SAFETY: `self.ptr` is a live non-null allocation of `self.len` initialized bytes from
        // `libghostty-vt`'s default allocator (`self.len` verified in `1..=isize::MAX`), immutable
        // until `Drop` frees it.
        #[allow(unsafe_code)]
        unsafe {
            std::slice::from_raw_parts(self.ptr.as_ptr(), self.len)
        }
    }

    pub(crate) fn to_vec(&self) -> Vec<u8> {
        self.as_bytes().to_vec()
    }

    pub(crate) fn to_string_lossy(&self) -> String {
        String::from_utf8_lossy(self.as_bytes()).into_owned()
    }
}

impl Drop for GhosttyAllocBuf {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.len` were returned by a `libghostty-vt` `*_alloc` function
        // invoked with the default (`NULL`) allocator and are freed exactly once here with `NULL`.
        #[allow(unsafe_code)]
        unsafe {
            ffi::ghostty_free(std::ptr::null(), self.ptr.as_ptr(), self.len);
        }
    }
}

/// Closed coordinate space for resolving an untracked [`GridRef`].
#[derive(Clone, Copy)]
pub(crate) enum PointCoordSpace {
    Screen,
    Viewport,
}

/// Output format for formatting an active selection.
#[derive(Clone, Copy)]
pub(crate) enum SelectionFormat {
    Plain,
    Html,
}

/// Output format for full-terminal or range serialization.
#[derive(Clone, Copy)]
pub(crate) enum TerminalFormat {
    VtFull,
}

impl TerminalFormat {
    fn to_options(self) -> GhosttyFormatterTerminalOptions {
        match self {
            Self::VtFull => GhosttyFormatterTerminalOptions::vt_full(),
        }
    }
}

/// Proof-carrying target for [`OwnedFormatter::format`]: either a whole terminal or a
/// [`SelectionRef`] that already binds its own owning terminal.
enum FormatScope<'a> {
    Full(&'a OwnedTerminal),
    Selection(&'a SelectionRef<'a>),
}

/// Ephemeral formatter borrowing a live [`OwnedTerminal`] so `ghostty_formatter_free` runs on
/// every exit path before the terminal can be mutated or dropped.
struct OwnedFormatter<'term> {
    raw: OwnedRaw,
    _term: PhantomData<&'term OwnedTerminal>,
}

impl<'term> OwnedFormatter<'term> {
    fn format(scope: FormatScope<'term>, format: TerminalFormat) -> Vec<u8> {
        let mut opts = format.to_options();
        let term = match scope {
            FormatScope::Full(term) => term,
            FormatScope::Selection(sel) => {
                opts.selection = &sel.raw;
                sel.term
            }
        };
        let mut raw: GhosttyFormatter = std::ptr::null_mut();
        // SAFETY: `term` is live and immutably borrowed for `'term`; `opts.selection` is either
        // null (`FormatScope::Full`) or points to `sel.raw`, which holds fresh grid refs obtained
        // from the same `term` with no intervening mutation; `NULL` selects the default allocator.
        #[allow(unsafe_code)]
        let formatter = unsafe {
            if ffi::ghostty_formatter_terminal_new(std::ptr::null(), &mut raw, term.as_ptr(), opts)
                != GHOSTTY_SUCCESS
            {
                return Vec::new();
            }
            let Some(ptr) = NonNull::new(raw) else {
                return Vec::new();
            };
            Self {
                raw: OwnedRaw::from_non_null(ptr, ffi::ghostty_formatter_free),
                _term: PhantomData,
            }
        };
        formatter
            .format_alloc()
            .map_or_else(Vec::new, |buf| buf.to_vec())
    }

    fn format_alloc(&self) -> Option<GhosttyAllocBuf> {
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut len = 0usize;
        // SAFETY: `self.raw` is a live `GhosttyFormatter` whose target terminal is borrowed for
        // `'term`; `NULL` selects the default allocator, matching `GhosttyAllocBuf::drop`.
        #[allow(unsafe_code)]
        let rc = unsafe {
            ffi::ghostty_formatter_format_alloc(
                self.raw.as_ptr(),
                std::ptr::null(),
                &mut ptr,
                &mut len,
            )
        };
        if rc != GHOSTTY_SUCCESS {
            return None;
        }
        NonNull::new(ptr).map(|ptr| GhosttyAllocBuf { ptr, len })
    }
}

impl OwnedTerminal {
    fn grid_ref_raw(&self, point: GridPoint) -> Option<GhosttyGridRef> {
        let raw_point = grid_point_to_ffi(point);
        let mut gref = GhosttyGridRef::default();
        // SAFETY: `self` is live, `raw_point` is mapped from the closed `GridPoint` enum, and
        // `gref` has `size` initialized via `Default`.
        #[allow(unsafe_code)]
        let rc = unsafe { ffi::ghostty_terminal_grid_ref(self.as_ptr(), raw_point, &mut gref) };
        (rc == GHOSTTY_SUCCESS).then_some(gref)
    }

    pub(crate) fn grid_ref(&self, point: GridPoint) -> Option<GridRef<'_>> {
        self.grid_ref_raw(point)
            .map(|raw| GridRef { term: self, raw })
    }

    pub(crate) fn selection(&self) -> Option<SelectionRef<'_>> {
        let mut sel = GhosttySelection::default();
        // SAFETY: `self` is live and `sel` has `size` initialized via `Default` for
        // `GHOSTTY_TERMINAL_DATA_SELECTION`.
        #[allow(unsafe_code)]
        let rc = unsafe {
            ffi::ghostty_terminal_get(
                self.as_ptr(),
                GHOSTTY_TERMINAL_DATA_SELECTION,
                (&mut sel as *mut GhosttySelection).cast(),
            )
        };
        (rc == GHOSTTY_SUCCESS).then_some(SelectionRef {
            term: self,
            raw: sel,
        })
    }

    pub(crate) fn selection_from_points(
        &self,
        start: GridPoint,
        end: GridPoint,
        rectangle: bool,
    ) -> Option<SelectionRef<'_>> {
        let start = self.grid_ref_raw(start)?;
        let end = self.grid_ref_raw(end)?;
        Some(SelectionRef {
            term: self,
            raw: GhosttySelection {
                size: std::mem::size_of::<GhosttySelection>(),
                start,
                end,
                rectangle,
            },
        })
    }

    pub(crate) fn clear_selection(&mut self) {
        // SAFETY: `self` is live and exclusively borrowed; `NULL` clears the tracked selection.
        #[allow(unsafe_code)]
        unsafe {
            let _ = ffi::ghostty_terminal_set(
                self.as_ptr(),
                GHOSTTY_TERMINAL_OPT_SELECTION,
                std::ptr::null(),
            );
        }
    }

    pub(crate) fn select_all(&mut self) -> bool {
        let mut sel = GhosttySelection::default();
        // SAFETY: `self` is live and `sel` is sized via `Default`; on success `sel` holds fresh
        // untracked grid refs from `self`, immediately copied into tracked state.
        #[allow(unsafe_code)]
        unsafe {
            if ffi::ghostty_terminal_select_all(self.as_ptr(), &mut sel) == GHOSTTY_SUCCESS {
                let _ = ffi::ghostty_terminal_set(
                    self.as_ptr(),
                    GHOSTTY_TERMINAL_OPT_SELECTION,
                    (&sel as *const GhosttySelection).cast(),
                );
                true
            } else {
                false
            }
        }
    }

    pub(crate) fn select_word(&mut self, point: GridPoint, boundaries: &[char]) -> bool {
        let Some(grid_ref) = self.grid_ref_raw(point) else {
            return false;
        };
        let mut stack = [0u32; 32];
        let heap;
        let codepoints: &[u32] = if boundaries.len() <= stack.len() {
            for (dst, &ch) in stack.iter_mut().zip(boundaries) {
                *dst = u32::from(ch);
            }
            &stack[..boundaries.len()]
        } else {
            heap = boundaries.iter().copied().map(u32::from).collect::<Vec<u32>>();
            &heap
        };
        let opts = GhosttyTerminalSelectWordOptions {
            size: std::mem::size_of::<GhosttyTerminalSelectWordOptions>(),
            grid_ref,
            boundary_codepoints: if codepoints.is_empty() {
                std::ptr::null()
            } else {
                codepoints.as_ptr()
            },
            boundary_codepoints_len: codepoints.len(),
        };
        let mut sel = GhosttySelection::default();
        // SAFETY: `self` is live, `opts.grid_ref` was just obtained from `self` with no
        // intervening mutation, `codepoints` holds only valid Unicode scalars converted from
        // `&[char]` (guaranteed within Zig `u21` range) and stays live across the call, and
        // `opts`/`sel` are sized; on success `sel` is immediately copied into tracked state.
        #[allow(unsafe_code)]
        unsafe {
            if ffi::ghostty_terminal_select_word(self.as_ptr(), &opts, &mut sel) == GHOSTTY_SUCCESS
            {
                let _ = ffi::ghostty_terminal_set(
                    self.as_ptr(),
                    GHOSTTY_TERMINAL_OPT_SELECTION,
                    (&sel as *const GhosttySelection).cast(),
                );
                true
            } else {
                false
            }
        }
    }

    pub(crate) fn select_line(&mut self, point: GridPoint) -> bool {
        let Some(grid_ref) = self.grid_ref_raw(point) else {
            return false;
        };
        let opts = GhosttyTerminalSelectLineOptions {
            size: std::mem::size_of::<GhosttyTerminalSelectLineOptions>(),
            grid_ref,
            whitespace: std::ptr::null(),
            whitespace_len: 0,
            semantic_prompt_boundary: false,
        };
        let mut sel = GhosttySelection::default();
        // SAFETY: `self` is live, `opts.grid_ref` was just obtained from `self` with no
        // intervening mutation, `whitespace == NULL` with `whitespace_len == 0` selects defaults,
        // and `opts`/`sel` are sized; on success `sel` is immediately copied into tracked state.
        #[allow(unsafe_code)]
        unsafe {
            if ffi::ghostty_terminal_select_line(self.as_ptr(), &opts, &mut sel) == GHOSTTY_SUCCESS
            {
                let _ = ffi::ghostty_terminal_set(
                    self.as_ptr(),
                    GHOSTTY_TERMINAL_OPT_SELECTION,
                    (&sel as *const GhosttySelection).cast(),
                );
                true
            } else {
                false
            }
        }
    }

    pub(crate) fn select_range(
        &mut self,
        start: GridPoint,
        end: GridPoint,
        rectangle: bool,
    ) -> bool {
        let (Some(start), Some(end)) = (self.grid_ref_raw(start), self.grid_ref_raw(end)) else {
            return false;
        };
        let sel = GhosttySelection {
            size: std::mem::size_of::<GhosttySelection>(),
            start,
            end,
            rectangle,
        };
        // SAFETY: `self` is live and exclusively borrowed; both `start` and `end` were just
        // obtained from `self` with no intervening mutation and are copied into tracked state.
        #[allow(unsafe_code)]
        unsafe {
            let _ = ffi::ghostty_terminal_set(
                self.as_ptr(),
                GHOSTTY_TERMINAL_OPT_SELECTION,
                (&sel as *const GhosttySelection).cast(),
            );
        }
        true
    }

    pub(crate) fn format(&self, format: TerminalFormat) -> Vec<u8> {
        OwnedFormatter::format(FormatScope::Full(self), format)
    }
}

/// Result of reading a cell's OSC 8 hyperlink URI into a caller-owned scratch buffer.
pub(crate) enum HyperlinkRead<'a> {
    None,
    TooLong,
    Uri(&'a str),
}

/// Untracked `GhosttyGridRef` borrowed from a specific [`OwnedTerminal`]. Carrying `term` prevents
/// mutating the terminal while live and prevents passing a ref obtained from one terminal into
/// another.
#[derive(Clone, Copy)]
pub(crate) struct GridRef<'term> {
    term: &'term OwnedTerminal,
    raw: GhosttyGridRef,
}

impl GridRef<'_> {
    pub(crate) fn point(&self, space: PointCoordSpace) -> Option<GhosttyPointCoordinate> {
        let tag = match space {
            PointCoordSpace::Screen => GHOSTTY_POINT_TAG_SCREEN,
            PointCoordSpace::Viewport => GHOSTTY_POINT_TAG_VIEWPORT,
        };
        let mut out = GhosttyPointCoordinate::default();
        // SAFETY: `self.raw` was obtained from `self.term` and `&'term OwnedTerminal` forbids any
        // intervening terminal mutation; `&mut out` is a valid writable out-pointer.
        #[allow(unsafe_code)]
        let rc = unsafe {
            ffi::ghostty_terminal_point_from_grid_ref(self.term.as_ptr(), &self.raw, tag, &mut out)
        };
        (rc == GHOSTTY_SUCCESS).then_some(out)
    }

    pub(crate) fn hyperlink_uri(&self) -> Option<String> {
        let mut buf = vec![0u8; 512];
        let (rc, mut len) = self.read_hyperlink_into(&mut buf);
        if rc == GHOSTTY_OUT_OF_SPACE && len > buf.len() {
            buf.resize(len, 0);
            let (rc2, len2) = self.read_hyperlink_into(&mut buf);
            if rc2 != GHOSTTY_SUCCESS || len2 == 0 || len2 > buf.len() {
                return None;
            }
            len = len2;
        } else if rc != GHOSTTY_SUCCESS || len == 0 || len > buf.len() {
            return None;
        }
        buf.truncate(len);
        String::from_utf8(buf).ok()
    }

    pub(crate) fn hyperlink_uri_into<'a>(&self, buf: &'a mut Vec<u8>) -> HyperlinkRead<'a> {
        if buf.len() < 512 {
            buf.resize(512, 0);
        }
        let (rc, mut len) = self.read_hyperlink_into(buf);
        if rc == GHOSTTY_OUT_OF_SPACE && len > buf.len() {
            if len > crate::types::MAX_HYPERLINK_URI_BYTES {
                return HyperlinkRead::TooLong;
            }
            buf.resize(len, 0);
            let (rc2, len2) = self.read_hyperlink_into(buf);
            if rc2 != GHOSTTY_SUCCESS || len2 == 0 || len2 > buf.len() {
                return HyperlinkRead::None;
            }
            len = len2;
        } else if rc != GHOSTTY_SUCCESS || len == 0 || len > buf.len() {
            return HyperlinkRead::None;
        }
        match std::str::from_utf8(&buf[..len]) {
            Ok(s) => HyperlinkRead::Uri(s),
            Err(_) => HyperlinkRead::None,
        }
    }

    fn read_hyperlink_into(&self, dst: &mut [u8]) -> (GhosttyResult, usize) {
        let mut len = 0usize;
        // SAFETY: `self.raw` was obtained from `self.term` with no intervening mutation (`&'term`
        // borrow); `dst` is writable for `dst.len()` bytes and `&mut len` is a valid out-pointer.
        #[allow(unsafe_code)]
        let rc = unsafe {
            ffi::ghostty_grid_ref_hyperlink_uri(&self.raw, dst.as_mut_ptr(), dst.len(), &mut len)
        };
        (rc, len)
    }
}

/// Untracked `GhosttySelection` borrowed from a specific [`OwnedTerminal`].
#[derive(Clone, Copy)]
pub(crate) struct SelectionRef<'term> {
    term: &'term OwnedTerminal,
    raw: GhosttySelection,
}

impl<'term> SelectionRef<'term> {
    /// Wraps a `GhosttySelection` produced from `term` in the current unmutated borrow.
    ///
    /// # Safety
    /// Both `raw.start` and `raw.end` must be valid untracked grid refs obtained from `term` with
    /// no intervening mutation on `term`.
    #[allow(unsafe_code)]
    pub(super) unsafe fn from_raw(term: &'term OwnedTerminal, raw: GhosttySelection) -> Self {
        Self { term, raw }
    }

    pub(crate) fn start(&self) -> GridRef<'term> {
        GridRef {
            term: self.term,
            raw: self.raw.start,
        }
    }

    pub(crate) fn end(&self) -> GridRef<'term> {
        GridRef {
            term: self.term,
            raw: self.raw.end,
        }
    }

    pub(crate) fn is_rectangle(&self) -> bool {
        self.raw.rectangle
    }

    pub(crate) fn format(
        &self,
        format: SelectionFormat,
        unwrap: bool,
        trim: bool,
    ) -> Option<GhosttyAllocBuf> {
        let emit = match format {
            SelectionFormat::Plain => GHOSTTY_FORMATTER_FORMAT_PLAIN,
            SelectionFormat::Html => GHOSTTY_FORMATTER_FORMAT_HTML,
        };
        let opts = GhosttyTerminalSelectionFormatOptions {
            size: std::mem::size_of::<GhosttyTerminalSelectionFormatOptions>(),
            emit,
            unwrap,
            trim,
            selection: &self.raw,
        };
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut len = 0usize;
        // SAFETY: `self.raw` belongs to `self.term` with no intervening mutation (`&'term` borrow);
        // `NULL` selects the default allocator, matching `GhosttyAllocBuf::drop`.
        #[allow(unsafe_code)]
        let rc = unsafe {
            ffi::ghostty_terminal_selection_format_alloc(
                self.term.as_ptr(),
                std::ptr::null(),
                opts,
                &mut ptr,
                &mut len,
            )
        };
        if rc != GHOSTTY_SUCCESS {
            return None;
        }
        NonNull::new(ptr).map(|ptr| GhosttyAllocBuf { ptr, len })
    }

    pub(crate) fn format_terminal(&self, format: TerminalFormat) -> Vec<u8> {
        OwnedFormatter::format(FormatScope::Selection(self), format)
    }
}
