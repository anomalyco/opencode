//! Explicit per-window poll cadence state machines (`PollCadence`, `Gate`, `IdleGates`,
//! `BgServerCadence`, `PerfPollClock`) and per-system deferral bitmasks for [`crate::tick`].
//!
//! All state machines, skip-mask classification, and certification logic live in
//! `opencode-feature-tick-cadence` (`features/tick-cadence`) behind
//! [`opencode_feature_tick_cadence::host::TickCadenceHost`]; this facade and [`adapter`] preserve
//! `NOW_MINUTE` / `NOW_SECOND` slot ownership, `App` clock methods, and every external
//! `crate::shell::tick_cadence::*` path and signature.

#![forbid(unsafe_code)]

mod adapter;

pub(crate) use adapter::{
    FastExitState, NOW_MINUTE, NOW_SECOND, capture_bg_ui_stamp, ensure_wrapped_inbox_wake,
    run_preamble, should_skip_system, sync_preamble, try_certify_fast_exit, try_fast_exit,
    wakers_current,
};
pub(crate) use opencode_feature_tick_cadence::background::{
    BgServerCadence, BgServerEvent, ParkedReadiness, step_bg_server_cadence,
};
#[cfg(feature = "perf-monitor")]
pub(crate) use opencode_feature_tick_cadence::cadence::PERF_POLL_WAKE_KEY;
pub(crate) use opencode_feature_tick_cadence::cadence::{
    BG_SRV_WAKE_KEY, CadenceCells, CadencePreSnap, CadenceWake, PollCadenceDecision, PollMode,
    WakeEffect, apply_wake, want_wake,
};
pub(crate) use opencode_feature_tick_cadence::cert::{DockFaceSnap, PreambleCache};
#[cfg(feature = "perf-monitor")]
pub(crate) use opencode_feature_tick_cadence::perf::{
    PerfPollClock, PerfPollEffect, PerfPollEvent, step_perf_poll_clock,
};
pub(crate) use opencode_feature_tick_cadence::skip_flags::{
    QUIET_DYNAMIC_CLEAR_MASK, is_fast_exit_covered_system, system_skip_flags,
};
