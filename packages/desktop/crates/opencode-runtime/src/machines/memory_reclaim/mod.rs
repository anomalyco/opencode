//! Pure headless explicit state machines for desktop memory reclamation.
//!
//! Each submodule depends strictly on `std` and `rune::time::Instant` and compiles
//! unconditionally across desktop OSes and `wasm32`; platform-specific TLS, `procwatch`,
//! `libc::mallopt`, Win32 heap workers, and `App` executors remain in
//! `apps/desktop/src/shell/memory_reclaim/`.

pub mod linux_purge;
pub mod slice;
pub mod sweep;
pub mod win_compact;
pub mod win_optimize;
