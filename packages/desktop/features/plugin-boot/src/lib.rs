//! Staged plugin boot, on-demand deferred adoption, `wasm32` single-flight pacing, and parent
//! plugin-root watching for OpenCode (Rune), decoupled behind [`host::PluginBootHost`].
//!
//! - [`host`]: object-safe [`host::PluginBootHost`] boundary and pure-data DTOs (`ReadMode`,
//!   `PluginLifeKind`, `PluginEntry`, `PluginVisit`, `FirstScreenPlan`, `AppHalfStamp`,
//!   `AdoptedPlugin`, `FolderScan`, `FoundQuery`, `HostQuery`, `TextQuery`, `StringListQuery`,
//!   `BootAction`, `BoolAction`, `ErasedCompiled`, and native-only `CompileJob`,
//!   `CompileSourcesFn`, `CompileHooks`).
//! - [`core`]: staged startup (`boot_builtin`, `setup`, `doze_owed`, `first_frame`,
//!   `finish_start_later`, `adopt_one`), native pipelined batch compilation, and `wasm32`
//!   `resume_page_later`.
//! - [`deferred`]: post-first-frame deferred loading (`start_one_later`, `finish_read_folders`,
//!   and native `LaterTurn` bounded-slice state machine).
//! - [`later`]: on-demand adoption of deferred plugins (commands, shortcuts, panel keys, menus,
//!   MCP tools, signals, visible session tabs/launchers, narrow mobile views, `Wait::Next` view
//!   wakes, and `wasm32` `merge_fresh_dormant_records`).
//! - `page_later` (`wasm32`-only): explicit single-flight `PageLater` / `PageLaterState` pacing
//!   state machine.
//! - [`watch_core`]: folder hot-reload watcher updates and parent plugin-root directory watching
//!   (`PluginRootWatcher` with `perf-monitor`-gated `estimated_bytes`, `refresh_watcher`, and
//!   native-only `finish_root_scan` / `poll_root_watcher`).
//!
//! The desktop host facade and adapter (`boot.rs` and `boot/adapter.rs`) stay in
//! `apps/desktop/src/plugin_host/runtime/` to preserve `PLUGIN_ROOT_WATCHER` slot ownership,
//! deferred window-thread delivery callbacks, `App` entrypoints, and
//! `plugin_host::runtime::boot::*` paths.

#![forbid(unsafe_code)]

pub mod core;
pub mod deferred;
pub mod host;
pub mod later;
#[cfg(target_arch = "wasm32")]
pub mod page_later;
#[path = "watch.rs"]
pub mod watch_core;
