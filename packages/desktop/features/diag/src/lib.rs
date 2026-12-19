//! Privacy-safe `.runecap` v1 diagnostic capture, offline time-travel viewer drawer, and live
//! motion logging for OpenCode (Rune).
//!
//! - [`host`]: object-safe [`host::DiagHost`] boundary and build-identity/dialog-callback DTOs.
//! - [`capture`]: strict `.runecap` v1 capture (`diag.save_capture` and `diag.inspect_capture`),
//!   with zero-sized no-op stubs on `wasm32`.
//! - [`motion_log`]: live motion-glitch recorder (`motion.jsonl`), with zero-sized no-op `Events`
//!   and `wanted() == false` stubs on `wasm32`.
//! - [`viewer`] (native only): offline `.runecap` v1 time-travel viewer drawer
//!   (`diag.open_capture`), with retained-heap accounting gated behind the `perf-monitor` feature.
//!
//! The opt-in `frame-profile` tab profiler (`tab_profile.rs`) remains desktop-only in
//! `apps/desktop/src/shell/diag/`.

#![forbid(unsafe_code)]

pub mod capture;
pub mod host;
pub mod motion_log;
#[cfg(not(target_arch = "wasm32"))]
pub mod viewer;
