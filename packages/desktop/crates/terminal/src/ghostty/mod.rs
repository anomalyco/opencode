//! Private RAII and lifetime-bound facade over `libghostty-vt` (`v1.4.0`).
//!
//! Separates owning handles ([`OwnedTerminal`], [`render::RenderScratch`], [`encode::KeyEncoder`],
//! [`encode::MouseEncoder`]), pinned callback state (`callbacks`), C-allocated byte buffers
//! ([`GhosttyAllocBuf`]), ephemeral formatters and untracked views (`refs`), and the live search
//! state machine (`search`). All handle types contain `NonNull` pointers and stay `!Send` and
//! `!Sync`.

mod callbacks;
pub(crate) mod encode;
mod refs;
pub(crate) mod render;
mod search;

use std::ffi::{c_char, c_int, c_void};
use std::ptr::NonNull;

use self::callbacks::{
    CallbackBox, on_bell, on_color_scheme, on_pwd_changed, on_render_hold, on_size,
    on_title_changed, on_write_pty,
};
use self::search::SearchState;
use crate::compress::StepOutcome;
use crate::ffi::{self, *};
use crate::types::ScrollOp;

pub(crate) use self::callbacks::CallbackState;
pub(crate) use self::refs::{HyperlinkRead, PointCoordSpace, SelectionFormat, SelectionRef, TerminalFormat};

/// Owning non-null opaque `libghostty-vt` handle paired at construction with its matching C free
/// function. Because `ptr` is `NonNull<c_void>`, every wrapper containing `OwnedRaw` is `!Send`
/// and `!Sync`.
pub(super) struct OwnedRaw {
    ptr: NonNull<c_void>,
    free: unsafe extern "C" fn(*mut c_void),
}

impl OwnedRaw {
    /// Allocates an opaque handle via `new_fn(NULL, &mut out)` and binds it to `free`.
    ///
    /// # Safety
    /// `new_fn` must initialize `out` with a non-null handle allocated by the default (`NULL`)
    /// allocator when returning `GHOSTTY_SUCCESS`, and `free` must be the exact matching
    /// destructor for handles created by `new_fn`.
    #[allow(unsafe_code)]
    pub(super) unsafe fn alloc(
        new_fn: unsafe extern "C" fn(*const GhosttyAllocator, *mut *mut c_void) -> GhosttyResult,
        free: unsafe extern "C" fn(*mut c_void),
        op: &str,
    ) -> Result<Self, String> {
        let mut raw: *mut c_void = std::ptr::null_mut();
        // SAFETY: `NULL` selects the default allocator, `&raw mut raw` is a valid stack out-pointer,
        // and the caller guarantees `new_fn`/`free` are a matching constructor/destructor pair.
        let rc = unsafe { new_fn(std::ptr::null(), &raw mut raw) };
        check(rc, op)?;
        let ptr = NonNull::new(raw)
            .ok_or_else(|| format!("libghostty-vt `{op}` returned null handle on success"))?;
        Ok(Self { ptr, free })
    }

    /// Adopts an already-allocated non-null handle paired with its matching destructor.
    ///
    /// # Safety
    /// `ptr` must be a uniquely owned handle allocated by the constructor paired with `free` under
    /// the default (`NULL`) allocator and not freed elsewhere.
    #[allow(unsafe_code)]
    pub(super) unsafe fn from_non_null(
        ptr: NonNull<c_void>,
        free: unsafe extern "C" fn(*mut c_void),
    ) -> Self {
        Self { ptr, free }
    }

    #[inline]
    pub(super) fn as_ptr(&self) -> *mut c_void {
        self.ptr.as_ptr()
    }
}

impl Drop for OwnedRaw {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was returned non-null on `GHOSTTY_SUCCESS` from the constructor
        // paired with `self.free`, and `Drop` executes at most once.
        #[allow(unsafe_code)]
        unsafe {
            (self.free)(self.ptr.as_ptr());
        }
    }
}

/// Closed set of borrowed terminal string properties.
#[derive(Clone, Copy)]
pub(crate) enum TerminalString {
    Title,
    Pwd,
}

/// Scalar terminal properties sampled alongside a rendered frame.
pub(crate) struct TerminalSnapshotMeta {
    pub(crate) scrollbar: GhosttyTerminalScrollbar,
    pub(crate) viewport_active: bool,
    pub(crate) alt_screen: bool,
    pub(crate) mouse_tracking: bool,
    pub(crate) kitty_flags: u8,
}

/// Owns a `GhosttyTerminal`, its lazily attached `GhosttySearch`, and the stable heap
/// [`CallbackState`] registered as `userdata`.
pub(crate) struct OwnedTerminal {
    // Drop order is guaranteed by Rust (declaration order):
    // 1. `search` detaches tracked search state from `raw` while `raw` is still alive.
    // 2. `raw` frees `GhosttyTerminal` while `cb` still lives at its stable heap address.
    // 3. `cb` reclaims `UnsafeCell<CallbackState>` only after `raw` has been freed.
    search: SearchState,
    raw: OwnedRaw,
    cb: CallbackBox,
}

impl OwnedTerminal {
    pub(crate) fn new(
        cols: u16,
        rows: u16,
        dark_scheme: bool,
        scrollback_max_bytes: usize,
    ) -> Result<Self, String> {
        let (cols, rows) = (cols.max(1), rows.max(1));
        let mut term_ptr: GhosttyTerminal = std::ptr::null_mut();
        // SAFETY: `cols` and `rows` are clamped `>= 1`, `NULL` selects the default allocator,
        // `&raw mut term_ptr` is a valid out-pointer, and on `GHOSTTY_SUCCESS` the non-null pointer
        // is paired with its matching destructor `ghostty_terminal_free`.
        #[allow(unsafe_code)]
        let raw = unsafe {
            check(
                ffi::ghostty_terminal_new(std::ptr::null(), &raw mut term_ptr, cols, rows),
                "terminal_new",
            )?;
            let ptr = NonNull::new(term_ptr)
                .ok_or_else(|| "libghostty-vt `terminal_new` returned null handle".to_string())?;
            OwnedRaw::from_non_null(ptr, ffi::ghostty_terminal_free)
        };
        let cb = CallbackBox::new(CallbackState {
            pty_writes: Vec::new(),
            bell_count: 0,
            title_dirty: false,
            pwd_dirty: false,
            render_held: false,
            dark_scheme,
            size: GhosttySizeReportSize {
                rows,
                columns: cols,
                cell_width: 8,
                cell_height: 18,
            },
            events: Vec::new(),
        });
        let mut terminal = Self {
            search: SearchState::Uninit,
            raw,
            cb,
        };
        terminal.configure_defaults(scrollback_max_bytes);
        Ok(terminal)
    }

    fn configure_defaults(&mut self, scrollback_max_bytes: usize) {
        let term = self.raw.as_ptr();
        // SAFETY: `term` is freshly allocated and exclusively borrowed via `&mut self`; `self.cb`
        // is declared after `self.raw` so `ghostty_terminal_free` runs before `self.cb` drops; no
        // Rust reference to `CallbackState` is live across registration or the initial `vt_write`;
        // every option pointer matches its key's C type.
        #[allow(unsafe_code)]
        unsafe {
            let _ = ffi::ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_USERDATA,
                self.cb.userdata(),
            );
            let _ = ffi::ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_WRITE_PTY,
                (on_write_pty as GhosttyTerminalWritePtyFn) as *const c_void,
            );
            let _ = ffi::ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_BELL,
                (on_bell as GhosttyTerminalBellFn) as *const c_void,
            );
            let _ = ffi::ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_TITLE_CHANGED,
                (on_title_changed as GhosttyTerminalTitleChangedFn) as *const c_void,
            );
            let _ = ffi::ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_PWD_CHANGED,
                (on_pwd_changed as GhosttyTerminalPwdChangedFn) as *const c_void,
            );
            let _ = ffi::ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_COLOR_SCHEME,
                (on_color_scheme as GhosttyTerminalColorSchemeFn) as *const c_void,
            );
            let _ = ffi::ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_SIZE,
                (on_size as GhosttyTerminalSizeFn) as *const c_void,
            );
            let _ = ffi::ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_RENDER_HOLD,
                (on_render_hold as GhosttyTerminalRenderHoldFn) as *const c_void,
            );

            let bar_style = GHOSTTY_TERMINAL_CURSOR_STYLE_BAR;
            let _ = ffi::ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_DEFAULT_CURSOR_STYLE,
                (&raw const bar_style).cast(),
            );
            let blink = true;
            let _ = ffi::ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_DEFAULT_CURSOR_BLINK,
                (&raw const blink).cast(),
            );
            // Apply DECSCUSR 0 so the initial screen cursor picks up default Bar + blink immediately.
            let decscusr = b"\x1b[0 q";
            ffi::ghostty_terminal_vt_write(term, decscusr.as_ptr(), decscusr.len());

            // Enable cursor blinking (mode 12) and Unicode grapheme clustering (mode 2027) by default.
            for mode in [GHOSTTY_MODE_CURSOR_BLINKING, GHOSTTY_MODE_GRAPHEME_CLUSTER] {
                let m = GhosttyTerminalModeQuery { mode, value: true };
                let _ = ffi::ghostty_terminal_set(
                    term,
                    GHOSTTY_TERMINAL_OPT_MODE_DEFAULT,
                    (&raw const m).cast(),
                );
                let _ = ffi::ghostty_terminal_set(
                    term,
                    GHOSTTY_TERMINAL_OPT_MODE,
                    (&raw const m).cast(),
                );
            }
        }
        self.set_scrollback_max_bytes(scrollback_max_bytes);
    }

    #[inline]
    pub(super) fn as_ptr(&self) -> GhosttyTerminal {
        self.raw.as_ptr()
    }

    #[inline]
    pub(crate) fn cb(&self) -> &CallbackState {
        self.cb.get()
    }

    #[inline]
    pub(crate) fn cb_mut(&mut self) -> &mut CallbackState {
        self.cb.get_mut()
    }

    pub(crate) fn apply_theme_colors(
        &mut self,
        fg: GhosttyColorRgb,
        bg: GhosttyColorRgb,
        cursor: GhosttyColorRgb,
        palette: &[GhosttyColorRgb; 256],
    ) {
        let term = self.raw.as_ptr();
        // SAFETY: `term` is live and exclusively borrowed; `fg`, `bg`, `cursor` are valid
        // `GhosttyColorRgb` values and `palette` has 256 elements as required by
        // `GHOSTTY_TERMINAL_OPT_COLOR_PALETTE`.
        #[allow(unsafe_code)]
        unsafe {
            let _ = ffi::ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_COLOR_FOREGROUND,
                (&raw const fg).cast(),
            );
            let _ = ffi::ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_COLOR_BACKGROUND,
                (&raw const bg).cast(),
            );
            let _ = ffi::ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_COLOR_CURSOR,
                (&raw const cursor).cast(),
            );
            let _ = ffi::ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_COLOR_PALETTE,
                palette.as_ptr().cast(),
            );
        }
    }

    pub(crate) fn set_scrollback_max_bytes(&mut self, max_bytes: usize) {
        // SAFETY: `self.raw` is live and exclusively borrowed; `&raw const max_bytes` matches
        // `size_t*` for `GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES`.
        #[allow(unsafe_code)]
        unsafe {
            let _ = ffi::ghostty_terminal_set(
                self.raw.as_ptr(),
                GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES,
                (&raw const max_bytes).cast(),
            );
        }
    }

    pub(crate) fn vt_write(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        // SAFETY: `self.raw` is live, `&mut self` serializes access and guarantees no Rust
        // reference to `self.cb` is live during synchronous callbacks, and `bytes` is valid for
        // `bytes.len()` readable bytes.
        #[allow(unsafe_code)]
        unsafe {
            ffi::ghostty_terminal_vt_write(self.raw.as_ptr(), bytes.as_ptr(), bytes.len());
        }
    }

    pub(crate) fn resize(&mut self, cols: u16, rows: u16, cell_w_px: u32, cell_h_px: u32) {
        let (cols, rows, cw, ch) = (cols.max(1), rows.max(1), cell_w_px.max(1), cell_h_px.max(1));
        // SAFETY: `self.raw` is live, dimensions are clamped `>= 1`, and `&mut self` serializes
        // access so no Rust reference to `self.cb` is live during synchronous callbacks.
        #[allow(unsafe_code)]
        unsafe {
            let _ = ffi::ghostty_terminal_resize(self.raw.as_ptr(), cols, rows, cw, ch);
        }
    }

    pub(crate) fn compression_activity(&self) -> u64 {
        let mut activity = 0u64;
        // SAFETY: `self.raw` is live and `&raw mut activity` is a valid writable `u64*`.
        #[allow(unsafe_code)]
        unsafe {
            let _ = ffi::ghostty_terminal_compression_activity(self.raw.as_ptr(), &raw mut activity);
        }
        activity
    }

    pub(crate) fn compress_incremental(&mut self) -> StepOutcome {
        let mut res: c_int = GHOSTTY_TERMINAL_COMPRESSION_RESULT_UNSUPPORTED;
        // SAFETY: `self.raw` is live, `&mut self` serializes terminal mutation, and `&raw mut res`
        // matches `GhosttyTerminalCompressionResult*` (`c_int*`).
        #[allow(unsafe_code)]
        let rc = unsafe {
            ffi::ghostty_terminal_compress(
                self.raw.as_ptr(),
                GHOSTTY_TERMINAL_COMPRESSION_MODE_INCREMENTAL,
                &raw mut res,
            )
        };
        if rc != GHOSTTY_SUCCESS {
            return StepOutcome::Unsupported;
        }
        match res {
            GHOSTTY_TERMINAL_COMPRESSION_RESULT_PENDING => StepOutcome::Pending,
            GHOSTTY_TERMINAL_COMPRESSION_RESULT_COMPLETE => StepOutcome::Complete,
            _ => StepOutcome::Unsupported,
        }
    }

    pub(crate) fn scroll_viewport(&mut self, op: ScrollOp) {
        let sv = match op {
            ScrollOp::Top => GhosttyTerminalScrollViewport::top(),
            ScrollOp::Bottom => GhosttyTerminalScrollViewport::bottom(),
            ScrollOp::Delta(delta) => GhosttyTerminalScrollViewport::delta(delta),
            ScrollOp::Row(row) => GhosttyTerminalScrollViewport::row(row),
            ScrollOp::Prompt(delta) => GhosttyTerminalScrollViewport::delta_prompt(delta),
        };
        // SAFETY: `self.raw` is live, `&mut self` serializes mutation, and `sv` is constructed
        // directly from the closed `ScrollOp` enum with a matching tag and zero-padded union.
        #[allow(unsafe_code)]
        unsafe {
            ffi::ghostty_terminal_scroll_viewport(self.raw.as_ptr(), sv);
        }
    }

    pub(crate) fn mode_enabled(&self, mode: GhosttyMode) -> bool {
        #[repr(C)]
        struct RawModeQuery {
            mode: GhosttyMode,
            value: u8,
        }
        const _: () = assert!(
            size_of::<RawModeQuery>() == size_of::<GhosttyTerminalModeQuery>()
                && align_of::<RawModeQuery>() == align_of::<GhosttyTerminalModeQuery>()
        );
        let mut q = RawModeQuery { mode, value: 0 };
        // SAFETY: `self.raw` is live; `RawModeQuery` matches `GhosttyTerminalModeQuery` layout
        // while receiving C's `bool` byte into `u8` so non-0/1 bit patterns cannot cause validity UB.
        #[allow(unsafe_code)]
        let rc = unsafe {
            ffi::ghostty_terminal_get(
                self.raw.as_ptr(),
                GHOSTTY_TERMINAL_DATA_MODE,
                (&raw mut q).cast(),
            )
        };
        rc == GHOSTTY_SUCCESS && q.value != 0
    }

    pub(crate) fn query_string(&self, kind: TerminalString) -> String {
        let data_key = match kind {
            TerminalString::Title => GHOSTTY_TERMINAL_DATA_TITLE,
            TerminalString::Pwd => GHOSTTY_TERMINAL_DATA_PWD,
        };
        let mut gs = GhosttyString {
            ptr: std::ptr::null(),
            len: 0,
        };
        // SAFETY: `self.raw` is live; both `TITLE` and `PWD` write a borrowed `GhosttyString`
        // valid until the next mutating call (`&self` prevents mutation while copying).
        #[allow(unsafe_code)]
        unsafe {
            let rc = ffi::ghostty_terminal_get(
                self.raw.as_ptr(),
                data_key,
                (&raw mut gs).cast(),
            );
            if rc != GHOSTTY_SUCCESS
                || gs.ptr.is_null()
                || gs.len == 0
                || gs.len > isize::MAX as usize
            {
                return String::new();
            }
            String::from_utf8_lossy(std::slice::from_raw_parts(gs.ptr, gs.len)).into_owned()
        }
    }

    pub(crate) fn cols(&self) -> u16 {
        let mut cols = 0u16;
        // SAFETY: `self.raw` is live and `&raw mut cols` matches `uint16_t*` for
        // `GHOSTTY_TERMINAL_DATA_COLS`.
        #[allow(unsafe_code)]
        unsafe {
            let _ = ffi::ghostty_terminal_get(
                self.raw.as_ptr(),
                GHOSTTY_TERMINAL_DATA_COLS,
                (&raw mut cols).cast(),
            );
        }
        cols
    }

    pub(crate) fn is_alt_screen(&self) -> bool {
        let mut active_screen: c_int = GHOSTTY_TERMINAL_SCREEN_PRIMARY;
        // SAFETY: `self.raw` is live and `&raw mut active_screen` matches `c_int*` for
        // `GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN`.
        #[allow(unsafe_code)]
        unsafe {
            let _ = ffi::ghostty_terminal_get(
                self.raw.as_ptr(),
                GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN,
                (&raw mut active_screen).cast(),
            );
        }
        active_screen == GHOSTTY_TERMINAL_SCREEN_ALTERNATE
    }

    pub(crate) fn scrollbar(&self) -> Option<GhosttyTerminalScrollbar> {
        let mut sb = GhosttyTerminalScrollbar::default();
        // SAFETY: `self.raw` is live and `&raw mut sb` matches `GhosttyTerminalScrollbar*` for
        // `GHOSTTY_TERMINAL_DATA_SCROLLBAR`.
        #[allow(unsafe_code)]
        let rc = unsafe {
            ffi::ghostty_terminal_get(
                self.raw.as_ptr(),
                GHOSTTY_TERMINAL_DATA_SCROLLBAR,
                (&raw mut sb).cast(),
            )
        };
        (rc == GHOSTTY_SUCCESS).then_some(sb)
    }

    pub(crate) fn snapshot_meta(&self) -> TerminalSnapshotMeta {
        let scrollbar = self.scrollbar().unwrap_or_default();
        let mut viewport_active: u8 = 1;
        let mut active_screen: c_int = GHOSTTY_TERMINAL_SCREEN_PRIMARY;
        let mut mouse_tracking: u8 = 0;
        let mut kitty_flags: u8 = 0;
        let term = self.raw.as_ptr();
        // SAFETY: `term` is live; C `bool*` out-parameters write into `u8` slots (1-byte C99 `_Bool`)
        // to prevent invalid-`bool` bit-pattern UB, and integer slots match their C types.
        #[allow(unsafe_code)]
        unsafe {
            let _ = ffi::ghostty_terminal_get(
                term,
                GHOSTTY_TERMINAL_DATA_VIEWPORT_ACTIVE,
                (&raw mut viewport_active).cast(),
            );
            let _ = ffi::ghostty_terminal_get(
                term,
                GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN,
                (&raw mut active_screen).cast(),
            );
            let _ = ffi::ghostty_terminal_get(
                term,
                GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING,
                (&raw mut mouse_tracking).cast(),
            );
            let _ = ffi::ghostty_terminal_get(
                term,
                GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS,
                (&raw mut kitty_flags).cast(),
            );
        }
        TerminalSnapshotMeta {
            scrollbar,
            viewport_active: viewport_active != 0,
            alt_screen: active_screen == GHOSTTY_TERMINAL_SCREEN_ALTERNATE,
            mouse_tracking: mouse_tracking != 0,
            kitty_flags,
        }
    }
}

/// Fills xterm's default 256-color palette table from `libghostty-vt`.
pub(crate) fn default_palette() -> [GhosttyColorRgb; 256] {
    let mut out = [GhosttyColorRgb::default(); 256];
    // SAFETY: `out` is a valid, aligned 256-element `GhosttyColorRgb` array as required by
    // `ghostty_color_palette_default`.
    #[allow(unsafe_code)]
    unsafe {
        ffi::ghostty_color_palette_default(out.as_mut_ptr());
    }
    out
}

/// Encodes a mode-2031 color-scheme report escape sequence.
pub(crate) fn color_scheme_report(dark: bool) -> Option<Vec<u8>> {
    let scheme = if dark {
        GHOSTTY_COLOR_SCHEME_DARK
    } else {
        GHOSTTY_COLOR_SCHEME_LIGHT
    };
    let mut buf = [0u8; 32];
    let mut written = 0usize;
    // SAFETY: `buf` is valid writable stack storage of `buf.len()` bytes and `&raw mut written` is
    // a valid out-pointer.
    #[allow(unsafe_code)]
    let rc = unsafe {
        ffi::ghostty_color_scheme_report_encode(
            scheme,
            buf.as_mut_ptr().cast::<c_char>(),
            buf.len(),
            &raw mut written,
        )
    };
    (rc == GHOSTTY_SUCCESS && written > 0 && written <= buf.len()).then(|| buf[..written].to_vec())
}

pub(super) fn check(rc: GhosttyResult, op: &str) -> Result<(), String> {
    if rc == GHOSTTY_SUCCESS {
        Ok(())
    } else {
        Err(format!("libghostty-vt `{op}` failed with code {rc}"))
    }
}
