//! Incremental cooldown cold-chunk transcript packing and transparent near-top unpacking for
//! OpenCode (Rune), decoupled behind [`host::ColdPackHost`].
//!
//! - [`host`]: object-safe [`host::ColdPackHost`] boundary and pure-data DTOs
//!   (`ParkedFingerprint`, `Fingerprint`, `ColdPackReadiness`, `PackRefs`, `RoutedSession`,
//!   `PackGuard`, `SessionGuard`, `RunningWork`, `UnpackSync`, `PageAction`, and native-only
//!   `NativePackGate`).
//! - [`driver`]: explicit per-server packing state machines (`TabIdle`, `DriverState`,
//!   `PackJobState`, `Driver`, and `wasm32`-only `WasmPackGate`).
//! - [`inspect`]: read-only [`inspect::ColdPackInspector`] shared between candidate selection and
//!   `perf-monitor`-gated export attribution (`ColdPackTiming`, `IneligibleReason`,
//!   `TranscriptPackClass`).
//! - [`near_top`]: explicit [`near_top::NearTopState`] timeline top-proximity state machine and
//!   `msg_...` row-key cold-chunk lookup.
//! - [`cold_pack`]: calm-tick 1-chunk packing driver (`poll_cold_pack`), bounded near-top /
//!   scroll-place / revert unpack hooks (`unpack_all_cold`, `unpack_cold_for_revert`,
//!   `read_toward_place`, `read_older`, `needs_history_fill`, `load_older`), and policy constants.
//! - `split` (`wasm32`-only, `#[doc(hidden)]`): safe `OnceLock` function-pointer hook table
//!   deferring active packing, inspection, and cold-chunk unpack/compression behind
//!   `#[rune::split("cold_pack")]` (or installed eagerly by `opencode-desktop` on unsplit web).
//!
//! The desktop host facade and adapter (`cold_pack.rs` and `cold_pack/adapter.rs`) stay in
//! `apps/desktop/src/session/pages/` to preserve `NATIVE_PACK_GATE` slot ownership,
//! `ParkedReadiness` mapping, `App` entrypoints, and `crate::session::pages::cold_pack::*` paths.

#![forbid(unsafe_code)]

pub mod cold_pack;
pub mod driver;
pub mod host;
pub mod inspect;
pub mod near_top;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub mod split;

use self::cold_pack::{
    ACTIVE_HEAVY_KEEP_TAIL, ACTIVE_HEAVY_MIN_BYTES, ACTIVE_IDLE, ACTIVE_KEEP_TAIL,
    ACTIVE_MIN_PACK_EXTRA, ACTIVE_VIEWPORT_MARGIN, ANCHOR_MARGIN, BG_HEAVY_KEEP_TAIL,
    BG_HEAVY_MIN_BYTES, BG_IDLE, BG_KEEP_TAIL, BG_MIN_PACK_EXTRA, CHUNK_PACE, UNPACK_GRACE,
};
#[cfg(feature = "perf-monitor")]
use self::inspect::ColdPackTiming;
