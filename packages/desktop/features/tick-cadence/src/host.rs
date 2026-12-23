//! Object-safe host boundary and pure-data DTOs for per-window tick cadence, quiet-mode deferral,
//! preamble caching, and clean-frame certification.
//!
//! All state machines, skip-mask classification, and certification deadline checks operate on
//! `&dyn TickCadenceHost` / `&mut dyn TickCadenceHost` so the cadence modules remain free of
//! desktop-crate internals, the host application, sibling feature crates, and the slot store.

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use rune::Tx;

use super::background::BgUiStamp;
use super::browser::BrowserDormancy;
#[cfg(not(target_arch = "wasm32"))]
use super::browser::BrowserDormancyKey;
use super::cadence::IdleActivity;
use super::cert::{CadenceCertKey, HistoryKey, ScaleKey};
use super::inputs::{QuietStamp, SlashPollStamp};
use super::rpc::LineRevealStamp;
use super::timeline::TimelineQuietInput;

/// Untracked non-`Tracked` epoch and async waker counters sampled around each tick.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct HostEpochs {
    pub plugin_epoch: u64,
    pub contrib_epoch: u64,
    pub wake_seq: u64,
    pub media_wake_seq: u64,
}

/// Short-circuit readiness classification for `BgServerCadence::can_skip_in_plan`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BgPlanStatus {
    /// Window is not in live mode (fixtures/previews skip background server polling).
    NotLive,
    /// Zero parked servers and no sidebar inbox redraw pending; skip only when `Idle`.
    Empty,
    /// Background servers must run (redraw pending, unthrottled, or waiting server present).
    Active,
    /// Parked servers are present under throttling; evaluate the cached cadence state.
    CheckCadence,
}

/// Host-owned waker slot wrapped once per installed `Waker` so wakeups bump an atomic counter.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WakerTarget {
    /// `launch.inbox_wake` (`parked_wake_seq`).
    Inbox,
    /// Embedded browser host message waker (`host_inbox_mail_seq`).
    #[cfg(not(target_arch = "wasm32"))]
    Browser,
}

/// Query mode for [`TickCadenceHost::probe_browser`].
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
pub enum BrowserProbeMode {
    /// Full dormancy-certified probe used at tick begin.
    Dormancy {
        host_inbox_mail_seq: u64,
        cached_key: Option<BrowserDormancyKey>,
    },
    /// Liveness-only probe used at tick finish to detect wakeups while skipped.
    ActiveOnly,
}

/// Result of probing the embedded browser engine and its dormancy certificate.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
pub enum BrowserProbeOutcome {
    /// Browser engine or a browser-adjacent surface needs polling.
    Active,
    /// Browser is inactive, but cannot be certified dormant yet.
    InactiveUncertified,
    /// Browser matched the caller's cached dormant key; bypass the slow probe.
    DormantHit,
    /// Browser was probed inactive and can now be certified dormant under this key.
    CertifyDormant(BrowserDormancyKey),
}

/// Non-generic, object-safe per-window host boundary for `tick_cadence`.
pub trait TickCadenceHost {
    /// Samples untracked live activity across modals, pickers, and optional surfaces (zero alloc).
    fn capture_idle_activity(&self) -> IdleActivity;

    /// Captures the O(1) UI-thread structural stamp for parked background server quiescence.
    fn capture_bg_ui_stamp(&self) -> BgUiStamp;

    /// Evaluates the fast pre-cadence background-server skip checks in short-circuit order.
    fn bg_plan_status(&self, throttle: bool) -> BgPlanStatus;

    /// Captures the O(1) untracked structural stamp that escalates `Quiet` ticks to `Full`.
    fn capture_quiet_stamp(&self, tx: &Tx) -> QuietStamp;

    /// Samples untracked inputs read by `composer_input.commands` and whether a fetch is pending.
    fn capture_slash_stamp(&self) -> (SlashPollStamp, bool);

    /// Captures `(stamp, next_wake_due)` for `line_reveal.poll` in strict O(1) time.
    fn capture_line_reveal_stamp(&self, tx: &Tx) -> (LineRevealStamp, Option<f64>);

    /// Samples untracked timeline animation/timer predicates and active-session structural versions.
    fn capture_timeline_quiet_input(&self, now: f64) -> TimelineQuietInput;

    /// Evaluates host-side untracked quiet-mode predicates and returns their `SKIP_*` bitmask
    /// (excluding `SKIP_TIMELINE_QUIET`, which the cadence core adds from `TimelineQuiet`).
    fn quiet_extra_skip_mask(&self, now: f64, tx: &Tx) -> u64;

    /// True when `servers.runtime` has no waiting launch and no unconsumed sidecar publication.
    fn can_skip_servers_runtime(&self) -> bool;

    /// True when `tabs.navigation` is idle and may be skipped on throttled ticks.
    fn is_nav_idle(&self) -> bool;

    /// O(1) quiet-settled predicate for `workspace_tools.rune_mcp`.
    fn is_rune_mcp_quiet_settled(&self, now: f64, full_mode: bool, input_waiting: bool) -> bool;

    /// Reads plugin/contrib epochs and async waker sequences without subscribing `Tracked` cells.
    fn host_epochs(&self) -> HostEpochs;

    /// Returns `true` if `plugin_epoch` or `contrib_epoch` changed since the snapshot,
    /// short-circuiting before reading `contrib_epoch` when `plugin_epoch` already moved and
    /// avoiding any plugin `Tracked` read or atomic wake-sequence loads.
    fn plugin_epochs_changed(&self, plugin_epoch: u64, contrib_epoch: u64) -> bool;

    /// Captures the full non-tracked + epoch key guarding `CadenceCleanCert`.
    fn capture_cert_key(
        &self,
        tx: &Tx,
        host_inbox_mail_seq: u64,
        parked_wake_seq: u64,
        dormancy: BrowserDormancy,
    ) -> CadenceCertKey;

    /// True when every host-owned interior-mutable queue covered by `skip_mask` is clean.
    fn cert_queues_clean(&self, tx: &Tx, skip_mask: u64) -> bool;

    /// Tightens `next_due` against all active host timers covered by `skip_mask` within
    /// `[now, window_end]`, returning `None` if an imminent or unbounded timer (or an
    /// `input_waiting`-dependent deferred `rune_mcp` sync) blocks certification.
    fn cert_host_next_due(
        &self,
        skip_mask: u64,
        now: f64,
        window_end: f64,
        next_due: f64,
        input_waiting: bool,
    ) -> Option<f64>;

    /// Wraps `target`'s installed waker once whenever a fresh waker appears, returning the updated
    /// `(waker_ptr, container_version)` cache entry.
    fn ensure_wrapped_waker(
        &mut self,
        target: WakerTarget,
        prev: (usize, u64),
        seq: &Arc<AtomicU64>,
    ) -> (usize, u64);

    /// Runs the cached preamble updates (device scale, raw clock, history sync, raw wall clock ms,
    /// whole-second/minute clock slot advancement, demo poll, and watch-stage focus clear).
    /// Returns `true` when the 1 Hz second clock published a new second.
    fn sync_preamble(
        &mut self,
        now: f64,
        tx: &Tx,
        scale: &mut Option<(ScaleKey, f32)>,
        history: &mut Option<HistoryKey>,
        last_clock_sec: &mut Option<i64>,
    ) -> bool;

    /// Probes embedded browser activity (and optionally checks/certifies dormancy).
    #[cfg(not(target_arch = "wasm32"))]
    fn probe_browser(&self, now_clock: f64, mode: BrowserProbeMode) -> BrowserProbeOutcome;

    /// O(1) quiet-settled predicate for `browser_rpc.poll`.
    #[cfg(not(target_arch = "wasm32"))]
    fn is_browser_rpc_quiet_settled(&self, browser_dormant: bool) -> bool;

    /// True when same-tick browser CDP/epoch arrivals prevent skipping `browser_rpc.poll`.
    #[cfg(not(target_arch = "wasm32"))]
    fn has_same_tick_browser_events(&self) -> bool;

    /// True when an updater wake arrived after the last updater poll snapshot (`updater.poll`).
    #[cfg(not(target_arch = "wasm32"))]
    fn has_pending_updater_wake(&self) -> bool;
}

const _: Option<&dyn TickCadenceHost> = None;
