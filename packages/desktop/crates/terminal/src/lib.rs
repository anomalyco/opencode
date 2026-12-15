//! Native Ghostty terminal core (`libghostty-vt` `v1.4.0`) and off-main-thread PTY session
//! worker for OpenCode (Rune).

// Unsafe FFI is confined to `ffi_fns`, `ghostty`, and the single native `polling::Poller::add`
// call in `inbox`; every other module declares `#![forbid(unsafe_code)]`.
#![deny(unsafe_code)]
#![deny(clippy::undocumented_unsafe_blocks)]

mod compress;
mod connection;
pub mod core;
pub mod ffi;
mod ffi_fns;
mod find;
mod ghostty;
mod grapheme;
mod inbox;
mod input;
mod marks;
pub mod persistent_pty;
mod publish;
pub mod pty;
mod pty_worker;
mod render_extract;
mod selection;
pub mod theme;
pub mod types;

pub use core::VtCore;
pub use ffi::GhosttyKey;
pub use grapheme::Grapheme;
pub use marks::CommandMark;
pub use pty::{
    DEFAULT_SCROLLBACK_LINES, MAX_PERSIST_SCROLLBACK, PersistedTerminal, RestoreState,
    SessionPersistHandle, SessionStatus, StreamHandle, TerminalConfig, TerminalSession,
};
pub use theme::{Rgb, TerminalTheme};
pub use types::{
    BgSpan, CellFlags, CursorShape, CursorSnapshot, FindHit, FindView, GridPoint, KeyAction, KeyInput, MouseBtn,
    MouseInput, MouseKind, RenderedCell, ScrollOp, ScrollbarSnapshot, SelectionOp, TerminalRow,
    TerminalSnapshot, UnderlineKind, VtEvent,
};

