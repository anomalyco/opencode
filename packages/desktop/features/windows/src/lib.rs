//! Window lifecycle core for OpenCode (Rune), decoupled behind [`host::WindowsHost`] and
//! [`host::WindowsEnv`].
//!
//! - [`host`]: object-safe [`host::WindowsHost`] boundary, pure-data DTOs, and `OnceLock`-registered
//!   [`host::WindowsStorage`] / [`host::WindowsEnv`] callback tables.
//! - [`registry`]: process-wide `App`-free open/opening window registry, `PreReg` state machine,
//!   focus ordering, `Kind`, `SETTINGS_WINDOW_ID`, `fnv1a_64`, `view_scale`, and `connect`.
//! - [`store_impl`]: persistent window ids, `wasm32` per-tab isolation, orphan adoption, row saves,
//!   and frame/layout/appearance persistence (with private `wasm32`-only `legacy_web` migration).
//! - [`placement`] (native): `Placement` and `PlacementSave` state machines, logical-to-physical
//!   conversion, display fitting, and Wayland scale helpers.
//! - [`persistence`]: `QuitSave` state machine, debounced placement saving, and close/quit flush.
//! - [`reopen_impl`]: `rune.closedWindows` archive, orphan sweep, expiry, and async restore (no-op
//!   stubs on `wasm32`).
//! - [`persist_poll_impl`]: `PersistDefer` state machine and deferred `windows.persist` poll/flush.
//! - [`close`]: `CloseKey` / `CloseWindow` policy, last-window hide/defer orchestration, and
//!   `close_all_windows` / `reveal`.
//! - [`shown`]: cross-window shown-session and active-server queries.
//! - [`taskbar`] (native): pure `Summary` and `Taskbar` badge/progress/flash state machine.
//!
//! Desktop-only shell wiring (`mod.rs`, `adapter`, `life.rs`, `open.rs`, `peer`, `settings_sync.rs`,
//! `tear.rs`, `tear_stories.rs`, and `tray.rs`) remains in `apps/desktop/src/workspace/windows/`.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use opencode_runtime::window::life;

pub mod close;
pub mod host;
#[cfg(target_arch = "wasm32")]
mod legacy_web;
#[path = "persist_poll.rs"]
pub mod persist_poll_impl;
pub mod persistence;
#[cfg(not(target_arch = "wasm32"))]
pub mod placement;
pub mod registry;
#[path = "reopen.rs"]
pub mod reopen_impl;
pub mod shown;
#[path = "store.rs"]
pub mod store_impl;
#[cfg(not(target_arch = "wasm32"))]
pub mod taskbar;
