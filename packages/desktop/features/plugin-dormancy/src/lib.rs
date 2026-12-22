//! Plugin dormancy lifecycle, periodic active-window sleep sweeps, page-scoped Settings wakes,
//! and quiescent poll gating for OpenCode (Rune), decoupled behind
//! [`dormant::host::PluginDormancyHost`].
//!
//! - [`dormant::host`]: object-safe [`dormant::host::PluginDormancyHost`] boundary and pure-data
//!   DTOs (`ServerEvent`, `ReadMode`, `WarmthRefs`, `PluginLife`, `PluginSlot`, `DeferredPlugin`,
//!   `ContribsTarget`, `SettingsPage`, `ActiveRoute`, `ServerSourceEntry`, `AppHalfFlags`,
//!   `TranscriptProbe`, `ZeroVmStamp`, `QuiescentCleanKey`, `VmScan`, `HostQuery`, `HostText`,
//!   `HostU64`, `HostClock`, `TimingQuery`, `PairQuery`, `TimerQuery`, `ReadSideEffect`,
//!   `DormancyAction`, and `BoolAction`).
//! - [`dormant::core`]: dormancy lifecycle (`doze`, `wake`, `forget`, `note_started`, `save`,
//!   `poll`, `locale_changed`), contribution-record matching, wake scheduling (`readiness`,
//!   `sync_idle_wake`), and the shared dormant app-half cache.
//! - [`dormant_sweep`]: periodic active-window sleep sweeps (`poll_active_sleep`, `sleep_unused`,
//!   `sleep_recorded`, `note_in_use`), activity/busy guards (`route_on_non_ready_server_cover`),
//!   and page-scoped Settings wakes (`record_matches_active_settings_page`, `wake_settings`).
//! - [`poll_state`]: explicit per-window quiescent poll gate (`PluginPollSlot`, `DormantWake`,
//!   `DormantReadiness`, `PollSnap`, `mark_dirty`, `check_zero_vm_quiescent`,
//!   `is_plugins_quiescent`, `plugin_quiescent_clean_due`, `check_quiescent`, and `settle`).
//!
//! The desktop host facade and adapter (`dormant.rs` and `dormant/adapter.rs`) plus thin
//! re-export facades (`dormant_sweep.rs` and `poll_state.rs`) stay in
//! `apps/desktop/src/plugin_host/runtime/` to preserve `Dormant` layout, `ActiveSleep`,
//! `PLUGIN_POLL_STATE` slot ownership, `poll_media`, storage/`event_wakes` forwarding, `App`
//! entrypoints, and existing `plugin_host::runtime::{dormant,dormant_sweep,poll_state}::*` paths.

#![forbid(unsafe_code)]

pub mod dormant {
    pub mod core;
    pub mod host;
}
pub mod dormant_sweep;
pub mod poll_state;
