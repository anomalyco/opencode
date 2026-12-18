//! Explicit per-window poll cadence state machines (`PollCadence`, `Gate`, `IdleGates`,
//! `BgServerCadence`, `PerfPollClock`) and per-system deferral bitmasks for [`crate::tick`].
//!
//! All state machines, skip-mask classification, and certification logic live behind
//! [`host::TickCadenceHost`] so the submodules are ready to move into a standalone feature crate;
//! this facade and [`adapter`] preserve `NOW_MINUTE` / `NOW_SECOND` slot ownership, `App` clock
//! methods, and every external `crate::shell::tick_cadence::*` path and signature.

#![forbid(unsafe_code)]

mod adapter;
mod background;
mod browser;
mod cadence;
mod cert;
mod host;
mod inputs;
#[cfg(feature = "perf-monitor")]
mod perf;
mod rpc;
mod second_clock;
mod skip_flags;
mod timeline;

pub(crate) use adapter::{
    NOW_MINUTE, NOW_SECOND, capture_bg_ui_stamp, ensure_wrapped_inbox_wake, run_preamble,
    should_skip_system,
};
pub(crate) use background::{
    BgServerCadence, BgServerEvent, ParkedReadiness, step_bg_server_cadence,
};
#[cfg(feature = "perf-monitor")]
pub(crate) use cadence::PERF_POLL_WAKE_KEY;
pub(crate) use cadence::{
    BG_SRV_WAKE_KEY, CadenceCells, CadencePreSnap, CadenceWake, PollCadenceDecision, PollMode,
    WakeEffect, apply_wake, want_wake,
};
pub(crate) use cert::{DockFaceSnap, PreambleCache};
#[cfg(feature = "perf-monitor")]
pub(crate) use perf::{PerfPollClock, PerfPollEffect, PerfPollEvent, step_perf_poll_clock};
pub(crate) use skip_flags::{QUIET_DYNAMIC_CLEAR_MASK, system_skip_flags};
