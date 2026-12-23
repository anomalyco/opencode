//! Raw C ABI types and constants for `libghostty-vt` (`v1.4.0`, commit `83fb95624b`).
//! Function declarations live in [`crate::ffi_fns`].

#![forbid(unsafe_code)]
#![allow(non_camel_case_types, dead_code)]

#[cfg_attr(terminal_wasm_guest, path = "ffi/input.rs")]
mod input;
#[cfg_attr(terminal_wasm_guest, path = "ffi/render.rs")]
mod render;

use std::ffi::{c_int, c_void};

#[cfg(any(not(target_arch = "wasm32"), terminal_wasm_guest))]
pub use crate::ffi_fns::*;
pub use input::*;
pub use render::*;

pub type GhosttyResult = c_int;
pub const GHOSTTY_SUCCESS: GhosttyResult = 0;
pub const GHOSTTY_OUT_OF_MEMORY: GhosttyResult = -1;
pub const GHOSTTY_INVALID_VALUE: GhosttyResult = -2;
pub const GHOSTTY_OUT_OF_SPACE: GhosttyResult = -3;
pub const GHOSTTY_NO_VALUE: GhosttyResult = -4;
pub const GHOSTTY_IO_ERROR: GhosttyResult = -5;
pub const GHOSTTY_LIMIT_EXCEEDED: GhosttyResult = -6;
pub const GHOSTTY_REJECTED: GhosttyResult = -7;

pub type GhosttyTerminal = *mut c_void;
pub type GhosttyFormatter = *mut c_void;
pub type GhosttyAllocator = c_void;

pub type GhosttyMode = u16;

pub const fn ghostty_mode_new(value: u16, ansi: bool) -> GhosttyMode {
    (value & 0x7FFF) | ((ansi as u16) << 15)
}

pub const GHOSTTY_MODE_DECCKM: GhosttyMode = ghostty_mode_new(1, false);
pub const GHOSTTY_MODE_DECOM: GhosttyMode = ghostty_mode_new(6, false);
pub const GHOSTTY_MODE_X10_MOUSE: GhosttyMode = ghostty_mode_new(9, false);
pub const GHOSTTY_MODE_CURSOR_BLINKING: GhosttyMode = ghostty_mode_new(12, false);
pub const GHOSTTY_MODE_CURSOR_VISIBLE: GhosttyMode = ghostty_mode_new(25, false);
pub const GHOSTTY_MODE_DECLRMM: GhosttyMode = ghostty_mode_new(69, false);
pub const GHOSTTY_MODE_NORMAL_MOUSE: GhosttyMode = ghostty_mode_new(1000, false);
pub const GHOSTTY_MODE_BUTTON_MOUSE: GhosttyMode = ghostty_mode_new(1002, false);
pub const GHOSTTY_MODE_ANY_MOUSE: GhosttyMode = ghostty_mode_new(1003, false);
pub const GHOSTTY_MODE_FOCUS_EVENT: GhosttyMode = ghostty_mode_new(1004, false);
pub const GHOSTTY_MODE_UTF8_MOUSE: GhosttyMode = ghostty_mode_new(1005, false);
pub const GHOSTTY_MODE_SGR_MOUSE: GhosttyMode = ghostty_mode_new(1006, false);
pub const GHOSTTY_MODE_ALT_SCROLL: GhosttyMode = ghostty_mode_new(1007, false);
pub const GHOSTTY_MODE_URXVT_MOUSE: GhosttyMode = ghostty_mode_new(1015, false);
pub const GHOSTTY_MODE_SGR_PIXELS_MOUSE: GhosttyMode = ghostty_mode_new(1016, false);
pub const GHOSTTY_MODE_ALT_SCREEN: GhosttyMode = ghostty_mode_new(1047, false);
pub const GHOSTTY_MODE_ALT_SCREEN_SAVE: GhosttyMode = ghostty_mode_new(1049, false);
pub const GHOSTTY_MODE_BRACKETED_PASTE: GhosttyMode = ghostty_mode_new(2004, false);
pub const GHOSTTY_MODE_SYNC_OUTPUT: GhosttyMode = ghostty_mode_new(2026, false);
pub const GHOSTTY_MODE_GRAPHEME_CLUSTER: GhosttyMode = ghostty_mode_new(2027, false);
pub const GHOSTTY_MODE_COLOR_SCHEME_REPORT: GhosttyMode = ghostty_mode_new(2031, false);
pub const GHOSTTY_MODE_IN_BAND_RESIZE: GhosttyMode = ghostty_mode_new(2048, false);
pub const GHOSTTY_MODE_PASTE_EVENTS: GhosttyMode = ghostty_mode_new(5522, false);

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct GhosttyString {
    pub ptr: *const u8,
    pub len: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct GhosttyBuffer {
    pub ptr: *mut u8,
    pub cap: usize,
    pub len: usize,
}

pub const GHOSTTY_POINT_TAG_ACTIVE: c_int = 0;
pub const GHOSTTY_POINT_TAG_VIEWPORT: c_int = 1;
pub const GHOSTTY_POINT_TAG_SCREEN: c_int = 2;
pub const GHOSTTY_POINT_TAG_HISTORY: c_int = 3;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GhosttyPointCoordinate {
    pub x: u16,
    pub y: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union GhosttyPointValue {
    pub coordinate: GhosttyPointCoordinate,
    pub _padding: [u64; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyPoint {
    pub tag: c_int,
    pub value: GhosttyPointValue,
}

impl GhosttyPoint {
    pub fn new(tag: c_int, x: u16, y: u32) -> Self {
        let mut value = GhosttyPointValue { _padding: [0; 2] };
        value.coordinate = GhosttyPointCoordinate { x, y };
        Self { tag, value }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct GhosttyGridRef {
    pub size: usize,
    pub node: *mut c_void,
    pub x: u16,
    pub y: u16,
}

impl Default for GhosttyGridRef {
    fn default() -> Self {
        Self {
            size: std::mem::size_of::<Self>(),
            node: std::ptr::null_mut(),
            x: 0,
            y: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct GhosttySelection {
    pub size: usize,
    pub start: GhosttyGridRef,
    pub end: GhosttyGridRef,
    pub rectangle: bool,
}

impl Default for GhosttySelection {
    fn default() -> Self {
        Self {
            size: std::mem::size_of::<Self>(),
            start: GhosttyGridRef::default(),
            end: GhosttyGridRef::default(),
            rectangle: false,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyTerminalSelectWordOptions {
    pub size: usize,
    pub grid_ref: GhosttyGridRef,
    pub boundary_codepoints: *const u32,
    pub boundary_codepoints_len: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyTerminalSelectLineOptions {
    pub size: usize,
    pub grid_ref: GhosttyGridRef,
    pub whitespace: *const u32,
    pub whitespace_len: usize,
    pub semantic_prompt_boundary: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyTerminalSelectionFormatOptions {
    pub size: usize,
    pub emit: c_int,
    pub unwrap: bool,
    pub trim: bool,
    pub selection: *const GhosttySelection,
}

pub const GHOSTTY_FORMATTER_FORMAT_PLAIN: c_int = 0;
pub const GHOSTTY_FORMATTER_FORMAT_VT: c_int = 1;
pub const GHOSTTY_FORMATTER_FORMAT_HTML: c_int = 2;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyFormatterScreenExtra {
    pub size: usize,
    pub cursor: bool,
    pub style: bool,
    pub hyperlink: bool,
    pub protection: bool,
    pub kitty_keyboard: bool,
    pub charsets: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyFormatterTerminalExtra {
    pub size: usize,
    pub palette: bool,
    pub modes: bool,
    pub scrolling_region: bool,
    pub tabstops: bool,
    pub pwd: bool,
    pub keyboard: bool,
    pub screen: GhosttyFormatterScreenExtra,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyFormatterTerminalOptions {
    pub size: usize,
    pub emit: c_int,
    pub unwrap: bool,
    pub trim: bool,
    pub extra: GhosttyFormatterTerminalExtra,
    pub selection: *const GhosttySelection,
}

impl GhosttyFormatterTerminalOptions {
    pub fn vt_full() -> Self {
        let screen = GhosttyFormatterScreenExtra {
            size: std::mem::size_of::<GhosttyFormatterScreenExtra>(),
            cursor: true,
            style: true,
            hyperlink: true,
            protection: false,
            kitty_keyboard: true,
            charsets: true,
        };
        let extra = GhosttyFormatterTerminalExtra {
            size: std::mem::size_of::<GhosttyFormatterTerminalExtra>(),
            palette: false,
            modes: true,
            scrolling_region: true,
            tabstops: false,
            pwd: true,
            keyboard: true,
            screen,
        };
        Self {
            size: std::mem::size_of::<Self>(),
            emit: GHOSTTY_FORMATTER_FORMAT_VT,
            unwrap: false,
            trim: true,
            extra,
            selection: std::ptr::null(),
        }
    }

    pub fn plain_trimmed() -> Self {
        let screen = GhosttyFormatterScreenExtra {
            size: std::mem::size_of::<GhosttyFormatterScreenExtra>(),
            cursor: false,
            style: false,
            hyperlink: false,
            protection: false,
            kitty_keyboard: false,
            charsets: false,
        };
        let extra = GhosttyFormatterTerminalExtra {
            size: std::mem::size_of::<GhosttyFormatterTerminalExtra>(),
            palette: false,
            modes: false,
            scrolling_region: false,
            tabstops: false,
            pwd: false,
            keyboard: false,
            screen,
        };
        Self {
            size: std::mem::size_of::<Self>(),
            emit: GHOSTTY_FORMATTER_FORMAT_PLAIN,
            unwrap: false,
            trim: true,
            extra,
            selection: std::ptr::null(),
        }
    }
}

pub const GHOSTTY_SCROLL_VIEWPORT_TOP: c_int = 0;
pub const GHOSTTY_SCROLL_VIEWPORT_BOTTOM: c_int = 1;
pub const GHOSTTY_SCROLL_VIEWPORT_DELTA: c_int = 2;
pub const GHOSTTY_SCROLL_VIEWPORT_ROW: c_int = 3;
pub const GHOSTTY_SCROLL_VIEWPORT_DELTA_PROMPT: c_int = 4;

#[repr(C)]
#[derive(Clone, Copy)]
pub union GhosttyTerminalScrollViewportValue {
    pub delta: isize,
    pub row: usize,
    pub delta_prompt: isize,
    pub _padding: [u64; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyTerminalScrollViewport {
    pub tag: c_int,
    pub value: GhosttyTerminalScrollViewportValue,
}

impl GhosttyTerminalScrollViewport {
    pub fn top() -> Self {
        Self {
            tag: GHOSTTY_SCROLL_VIEWPORT_TOP,
            value: GhosttyTerminalScrollViewportValue { _padding: [0; 2] },
        }
    }

    pub fn bottom() -> Self {
        Self {
            tag: GHOSTTY_SCROLL_VIEWPORT_BOTTOM,
            value: GhosttyTerminalScrollViewportValue { _padding: [0; 2] },
        }
    }

    pub fn delta(delta: isize) -> Self {
        let mut value = GhosttyTerminalScrollViewportValue { _padding: [0; 2] };
        value.delta = delta;
        Self { tag: GHOSTTY_SCROLL_VIEWPORT_DELTA, value }
    }

    pub fn row(row: usize) -> Self {
        let mut value = GhosttyTerminalScrollViewportValue { _padding: [0; 2] };
        value.row = row;
        Self { tag: GHOSTTY_SCROLL_VIEWPORT_ROW, value }
    }

    pub fn delta_prompt(delta_prompt: isize) -> Self {
        let mut value = GhosttyTerminalScrollViewportValue { _padding: [0; 2] };
        value.delta_prompt = delta_prompt;
        Self { tag: GHOSTTY_SCROLL_VIEWPORT_DELTA_PROMPT, value }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GhosttyTerminalScrollbar {
    pub total: u64,
    pub offset: u64,
    pub len: u64,
}

pub const GHOSTTY_TERMINAL_SCREEN_PRIMARY: c_int = 0;
pub const GHOSTTY_TERMINAL_SCREEN_ALTERNATE: c_int = 1;

pub const GHOSTTY_TERMINAL_CURSOR_STYLE_BAR: c_int = 0;
pub const GHOSTTY_TERMINAL_CURSOR_STYLE_BLOCK: c_int = 1;
pub const GHOSTTY_TERMINAL_CURSOR_STYLE_UNDERLINE: c_int = 2;
pub const GHOSTTY_TERMINAL_CURSOR_STYLE_BLOCK_HOLLOW: c_int = 3;

pub const GHOSTTY_COLOR_SCHEME_LIGHT: c_int = 0;
pub const GHOSTTY_COLOR_SCHEME_DARK: c_int = 1;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct GhosttySizeReportSize {
    pub rows: u16,
    pub columns: u16,
    pub cell_width: u32,
    pub cell_height: u32,
}

pub const GHOSTTY_TERMINAL_OPT_USERDATA: c_int = 0;
pub const GHOSTTY_TERMINAL_OPT_WRITE_PTY: c_int = 1;
pub const GHOSTTY_TERMINAL_OPT_BELL: c_int = 2;
pub const GHOSTTY_TERMINAL_OPT_TITLE_CHANGED: c_int = 5;
pub const GHOSTTY_TERMINAL_OPT_SIZE: c_int = 6;
pub const GHOSTTY_TERMINAL_OPT_COLOR_SCHEME: c_int = 7;
pub const GHOSTTY_TERMINAL_OPT_COLOR_FOREGROUND: c_int = 11;
pub const GHOSTTY_TERMINAL_OPT_COLOR_BACKGROUND: c_int = 12;
pub const GHOSTTY_TERMINAL_OPT_COLOR_CURSOR: c_int = 13;
pub const GHOSTTY_TERMINAL_OPT_COLOR_PALETTE: c_int = 14;
pub const GHOSTTY_TERMINAL_OPT_SELECTION: c_int = 21;
pub const GHOSTTY_TERMINAL_OPT_DEFAULT_CURSOR_STYLE: c_int = 22;
pub const GHOSTTY_TERMINAL_OPT_DEFAULT_CURSOR_BLINK: c_int = 23;
pub const GHOSTTY_TERMINAL_OPT_PWD_CHANGED: c_int = 25;
pub const GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES: c_int = 27;
pub const GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES: c_int = 28;
pub const GHOSTTY_TERMINAL_OPT_MODE_DEFAULT: c_int = 33;
pub const GHOSTTY_TERMINAL_OPT_MODE: c_int = 34;
pub const GHOSTTY_TERMINAL_OPT_RENDER_HOLD: c_int = 41;

pub const GHOSTTY_TERMINAL_DATA_COLS: c_int = 1;
pub const GHOSTTY_TERMINAL_DATA_ROWS: c_int = 2;
pub const GHOSTTY_TERMINAL_DATA_CURSOR_X: c_int = 3;
pub const GHOSTTY_TERMINAL_DATA_CURSOR_Y: c_int = 4;
pub const GHOSTTY_TERMINAL_DATA_CURSOR_PENDING_WRAP: c_int = 5;
pub const GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN: c_int = 6;
pub const GHOSTTY_TERMINAL_DATA_CURSOR_VISIBLE: c_int = 7;
pub const GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS: c_int = 8;
pub const GHOSTTY_TERMINAL_DATA_SCROLLBAR: c_int = 9;
pub const GHOSTTY_TERMINAL_DATA_CURSOR_STYLE: c_int = 10;
pub const GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING: c_int = 11;
pub const GHOSTTY_TERMINAL_DATA_TITLE: c_int = 12;
pub const GHOSTTY_TERMINAL_DATA_PWD: c_int = 13;
pub const GHOSTTY_TERMINAL_DATA_TOTAL_ROWS: c_int = 14;
pub const GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS: c_int = 15;
pub const GHOSTTY_TERMINAL_DATA_SELECTION: c_int = 31;
pub const GHOSTTY_TERMINAL_DATA_VIEWPORT_ACTIVE: c_int = 32;
pub const GHOSTTY_TERMINAL_DATA_MODE: c_int = 37;

pub const GHOSTTY_TERMINAL_COMPRESSION_MODE_INCREMENTAL: c_int = 0;

pub const GHOSTTY_TERMINAL_COMPRESSION_RESULT_UNSUPPORTED: c_int = 0;
pub const GHOSTTY_TERMINAL_COMPRESSION_RESULT_PENDING: c_int = 1;
pub const GHOSTTY_TERMINAL_COMPRESSION_RESULT_COMPLETE: c_int = 2;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyTerminalModeQuery {
    pub mode: GhosttyMode,
    pub value: bool,
}

/// A search over a terminal's screens and scrollback (`vt/search.h`).
pub type GhosttySearch = *mut c_void;

pub const GHOSTTY_SEARCH_DATA_TOTAL_MATCHES: c_int = 2;
pub const GHOSTTY_SEARCH_DATA_SELECTED_INDEX: c_int = 3;
pub const GHOSTTY_SEARCH_DATA_SELECTED_MATCH: c_int = 4;
pub const GHOSTTY_SEARCH_DATA_VIEWPORT_MATCHES: c_int = 6;
pub const GHOSTTY_SEARCH_OPT_NEEDLE: c_int = 0;
pub const GHOSTTY_SEARCH_OPT_SELECT_NEXT: c_int = 1;
pub const GHOSTTY_SEARCH_OPT_SELECT_PREV: c_int = 2;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct GhosttySelectionBuffer {
    pub ptr: *mut GhosttySelection,
    pub cap: usize,
    pub len: usize,
}
