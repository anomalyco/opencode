//! Session-tab hover preview (`tab-popover.tsx`, `tab-popover-machine.ts`, `tab-popover.css`)
//! for OpenCode (Rune): resting on a session tab for 750 ms shows a card with its project, full
//! title, folder, and (when multiple servers are listed and the tab is not on the built-in server)
//! server name; once one has shown, the next tab's card shows immediately while the pointer hops
//! across tabs within 500 ms. It snaps under a top tab (`bottom-start`, 6 away) or beside a side
//! tab (`right-start` / `left-start` in RTL, 6 away, `#63074`), without animating. A drag, press,
//! rename, or the tab's context menu keeps it away.
//!
//! - [`host`]: object-safe [`host::TabPreviewHost`] boundary and [`host::TabCard`] DTO.
//! - [`preview`]: two-machine hover/warm-streak controller (`Preview`, `Card`, `State`),
//!   `rune-knobs` tuning definitions (`TAB_PREVIEW_KNOBS`, `TAB_PREVIEW_SURFACE`), `poll`, and
//!   `view` (delegating to the native floating popup when eligible or falling back to an anchored
//!   in-window overlay).
//! - [`floating`]: per-window `PopupHost` bridge (`PopupBridge`, `TabPreviewPopup`) and lifecycle
//!   hooks (`setup_waker`, `wake_epoch`, `trim_idle`, `on_visibility`, `on_close`, plus native-only
//!   `on_frame_drawn` and `on_window_focus`, and `perf-monitor`-gated `estimated_bytes`), with
//!   zero-sized no-op stubs on `wasm32`.
//!
//! Internal modules (`card`, `scroll`, and native-only `machine` and `popup_host`) stay private
//! to the crate. The desktop host adapter (`tab_preview.rs` and `tab_preview/adapter.rs`) stays in
//! `apps/desktop/src/shell/view/` to preserve `crate::view::tab_preview::*` paths, kernel slot
//! ownership, `Feature<App>` registration, and `App` forwarding methods.

#![forbid(unsafe_code)]

mod card;
pub mod floating;
pub mod host;
#[cfg(not(target_arch = "wasm32"))]
mod machine;
#[cfg(not(target_arch = "wasm32"))]
mod popup_host;
pub mod preview;
mod scroll;
