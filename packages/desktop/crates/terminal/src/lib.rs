//! Native Ghostty terminal core (`libghostty-vt` `v1.4.0`) and off-main-thread PTY session
//! worker for OpenCode (Rune).

// Unsafe FFI is confined to `ffi_fns`, `ghostty`, and the single native `polling::Poller::add`
// call in `inbox`; every other module (and the entire `wasm32` host build) forbids unsafe code.
#![cfg_attr(target_arch = "wasm32", forbid(unsafe_code))]
#![cfg_attr(not(target_arch = "wasm32"), deny(unsafe_code))]
#![deny(clippy::undocumented_unsafe_blocks)]

mod compress;
mod connection;
#[cfg(not(target_arch = "wasm32"))]
pub mod core;
pub mod ffi;
#[cfg(not(target_arch = "wasm32"))]
mod ffi_fns;
#[cfg(not(target_arch = "wasm32"))]
mod find;
#[cfg(not(target_arch = "wasm32"))]
mod ghostty;
mod grapheme;
mod inbox;
#[cfg(not(target_arch = "wasm32"))]
mod input;
#[cfg(not(target_arch = "wasm32"))]
mod marks;
pub mod persistent_pty;
mod publish;
pub mod pty;
mod pty_worker;
#[cfg(not(target_arch = "wasm32"))]
mod render_extract;
#[cfg(not(target_arch = "wasm32"))]
mod selection;
pub mod stream;
pub mod theme;
pub mod types;
#[cfg(target_arch = "wasm32")]
mod wasm;

#[cfg(not(target_arch = "wasm32"))]
pub use core::VtCore;
#[cfg(target_arch = "wasm32")]
pub use wasm::WasmVtCore as VtCore;
/// Total bytes held in live `terminal.wasm` guest scratch slabs (off the host Rust allocator).
#[cfg(target_arch = "wasm32")]
pub fn guest_scratch_bytes() -> usize {
    wasm::total_guest_scratch_bytes()
}
pub use ffi::GhosttyKey;
pub use grapheme::Grapheme;
pub use types::CommandMark;
pub use pty::{
    DEFAULT_SCROLLBACK_LINES, MAX_PERSIST_SCROLLBACK, PersistedTerminal, RestoreState,
    SessionPersistHandle, SessionStatus, StreamHandle, TerminalConfig, TerminalSession,
};
pub use stream::{StreamEvent, spawn_stream_with_events};
pub use theme::{Rgb, TerminalTheme};
pub use types::{
    BgSpan, CellFlags, CursorShape, CursorSnapshot, FindHit, FindView, GridPoint, HyperlinkSpan, HyperlinkView, KeyAction, KeyInput, MouseBtn,
    MouseInput, MouseKind, RenderedCell, ScrollOp, ScrollbarSnapshot, SelectionOp, TerminalRow,
    TerminalSnapshot, UnderlineKind, VtEvent,
};

