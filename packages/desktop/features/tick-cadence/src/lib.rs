//! Per-window poll cadence core for OpenCode (Rune), decoupled behind [`host::TickCadenceHost`].
//!
//! - [`host`]: object-safe [`host::TickCadenceHost`] boundary and pure-data DTOs (`HostEpochs`,
//!   `BgPlanStatus`, `WakerTarget`, and native-only `BrowserProbeMode` / `BrowserProbeOutcome`).
//! - [`cadence`]: `PollCadence`, `Gate`, `IdleGates`, `IdleActivity`, `WakeEffect`, `CadenceWake`,
//!   `CadenceCells`, `step_poll_cadence`, `apply_wake`, and wake-key / interval constants.
//! - [`background`]: parked background-server `ParkedReadiness`, `BgUiStamp`, `BgServerCadence`,
//!   and `step_bg_server_cadence`.
//! - [`browser`]: `BrowserDormancy` state machine, `BrowserDormancyKey`, and `probe` / `is_active`
//!   (with `wasm32` no-op stubs).
//! - [`cert`]: `PreambleCache`, `DockFaceSnap`, `ScaleKey`, `HistoryKey`, `wrap_waker`,
//!   `ensure_wrapped_inbox_wake`, `run_preamble`, and `CadenceCertState` clean-frame certification.
//! - [`inputs`]: `QuietStamp`, `SlashPollStamp`, and `str_hash`.
//! - `perf` (`perf-monitor` feature): `PerfPollClock` 4 Hz cadence and trailing-wake state machine.
//! - [`rpc`]: `is_browser_rpc_quiet_settled`, `hash_pair`, `LineRevealStamp`, and
//!   `LineRevealQuiet`.
//! - [`second_clock`]: demand-driven 1 Hz `SecondClock` and `SecondClockUpdate`.
//! - [`skip_flags`]: `SKIP_*` deferral bitmasks, `QUIET_DYNAMIC_CLEAR_MASK`, `system_skip_flags`,
//!   and `should_skip_system`.
//! - [`timeline`]: `TimelineStamp`, `TimelineQuiet`, `TimelineQuietInput`, and
//!   `step_timeline_quiet`.
//!
//! All 11 modules are referenced directly by the desktop host facade and adapter
//! (`tick_cadence.rs`, `tick_cadence/adapter.rs`, `adapter/cert.rs`, and native-only
//! `adapter/browser.rs`) remaining in `apps/desktop/src/shell/`.

#![forbid(unsafe_code)]

pub mod background;
pub mod browser;
pub mod cadence;
pub mod cert;
pub mod host;
pub mod inputs;
#[cfg(feature = "perf-monitor")]
pub mod perf;
pub mod rpc;
pub mod second_clock;
pub mod skip_flags;
pub mod timeline;
