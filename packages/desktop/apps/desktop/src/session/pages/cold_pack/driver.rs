//! Explicit state machines for incremental cold-chunk packing (`TabIdle`, `DriverState`,
//! `PackJobState`, `Driver`) and narrow structural fingerprints.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use opencode_kit::model::{ColdChunk, Transcript};
use opencode_kit::servers::ServerKey;
use rune::Tracked;
use rune::time::Instant;
use rustc_hash::FxHashMap;

use super::UNPACK_GRACE;
#[cfg(feature = "perf-monitor")]
use super::{BG_IDLE, BG_KEEP_TAIL, BG_MIN_PACK_EXTRA, CHUNK_PACE, ColdPackTiming};
use crate::App;
use crate::tick::ParkedReadiness;

/// Quiet delay after the last user input before `wasm32` starts a main-thread JSPI
/// cold-pack compression fiber.
#[cfg(target_arch = "wasm32")]
const WASM_PACK_INPUT_IDLE: Duration = Duration::from_millis(750);
/// Recheck deferral while actively scrolling, pressing, or dragging on `wasm32`.
#[cfg(target_arch = "wasm32")]
const WASM_PACK_SCROLL_DEFER: Duration = Duration::from_millis(250);
/// Hard cap on consecutive deferrals under continuous input/pointer motion so `wasm32` cold-pack
/// compression never starves indefinitely (`10 s`).
#[cfg(target_arch = "wasm32")]
const WASM_PACK_MAX_DEFER: Duration = Duration::from_secs(10);

/// Persistent explicit state machine governing `wasm32` cold-pack idle gating with a bounded
/// maximum deferral so continuous input/pointer motion cannot starve memory reclamation forever.
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum WasmPackGate {
    #[default]
    Ready,
    /// Deferring a ready candidate since `since` (clamped to `since + WASM_PACK_MAX_DEFER`).
    Deferred { since: Instant },
}

#[cfg(target_arch = "wasm32")]
pub(super) enum WasmPackGateEvent {
    /// A packable candidate is ready; either defer until idle/max-defer or allow one bounded slice.
    CandidateReady { now: Instant, last_input: Option<Instant>, interactive: bool },
    /// No packable candidate remains or driver state was reset.
    Reset,
}

#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WasmPackGateEffect {
    Allow,
    Defer { until: Instant },
}

#[cfg(target_arch = "wasm32")]
pub(super) fn step_wasm_pack_gate(
    state: &mut WasmPackGate,
    event: WasmPackGateEvent,
) -> WasmPackGateEffect {
    match event {
        WasmPackGateEvent::Reset => {
            *state = WasmPackGate::Ready;
            WasmPackGateEffect::Allow
        }
        WasmPackGateEvent::CandidateReady { now, last_input, interactive } => {
            let idle_due = last_input.map(|at| at + WASM_PACK_INPUT_IDLE).filter(|&due| due > now);
            let scroll_due = interactive.then(|| now + WASM_PACK_SCROLL_DEFER);
            let wanted_due = match (idle_due, scroll_due) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (Some(d), None) | (None, Some(d)) => Some(d),
                (None, None) => None,
            };
            let Some(wanted) = wanted_due else {
                *state = WasmPackGate::Ready;
                return WasmPackGateEffect::Allow;
            };
            let since = match *state {
                WasmPackGate::Ready => now,
                WasmPackGate::Deferred { since } => since,
            };
            let hard_cap = since + WASM_PACK_MAX_DEFER;
            if now >= hard_cap {
                *state = WasmPackGate::Ready;
                return WasmPackGateEffect::Allow;
            }
            let until = wanted.min(hard_cap);
            *state = WasmPackGate::Deferred { since };
            WasmPackGateEffect::Defer { until }
        }
    }
}

/// Per-session idle and post-unpack grace state tracked by [`Driver`].
#[derive(Clone, Copy, Debug)]
pub(super) enum TabIdle {
    Active { idle_since: Instant, grace_until: Option<Instant> },
    Cooling { since: Instant, grace_until: Option<Instant> },
}

impl TabIdle {
    fn grace_until(self) -> Option<Instant> {
        match self {
            Self::Active { grace_until, .. } | Self::Cooling { grace_until, .. } => grace_until,
        }
    }

    fn note_unpacked(prev: Option<Self>, at: Instant, is_active: bool) -> Self {
        let until = at + UNPACK_GRACE;
        let merged = prev.and_then(Self::grace_until).map_or(until, |g| g.max(until));
        match prev {
            Some(Self::Active { idle_since, .. }) if is_active => {
                Self::Active { idle_since: idle_since.max(at), grace_until: Some(merged) }
            }
            Some(Self::Cooling { since, .. }) if !is_active => {
                Self::Cooling { since, grace_until: Some(merged) }
            }
            _ if is_active => Self::Active { idle_since: at, grace_until: Some(merged) },
            _ => Self::Cooling { since: at, grace_until: Some(merged) },
        }
    }
}

/// Narrow structural fingerprint for parked servers (omits active-window `route`, `ends`, and
/// modal versions so scrolling or typing on the active server never wakes parked servers).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ParkedFingerprint {
    pub(crate) active_server_ver: u64,
    pub(crate) running_ver: u64,
    pub(crate) sessions_ver: (u64, u64),
    pub(crate) transcripts_len: usize,
    pub(crate) unpack_seq: u64,
    pub(crate) turn_or_tool_settled_seq: u64,
}

/// Untracked snapshot avoiding both allocations and `Tracked<pages>` mutations on steady-state
/// frames. Re-evaluates automatically when route, scroll follow, running set, pending starts,
/// session metadata (e.g. `revert`), modal overlays, unpack sequence, or resident transcript count
/// changes — zero perpetual idle polling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Fingerprint {
    pub(super) route_ver: u64,
    pub(super) ends_ver: u64,
    pub(super) running_ver: u64,
    pub(super) starts_ver: u64,
    pub(super) sessions_ver: (u64, u64),
    pub(super) find_ver: u64,
    pub(super) fork_ver: u64,
    pub(super) jump_ver: u64,
    pub(super) rewind_ver: u64,
    pub(super) transcripts_len: usize,
    pub(super) unpack_seq: u64,
    pub(super) turn_or_tool_settled_seq: u64,
    pub(super) active_server_ver: u64,
}

impl Fingerprint {
    pub(super) fn capture(s: &App) -> Self {
        let slots = &s.kernel.slots;
        // Omit `transcripts` and `line_hold` versions so streaming deltas never trigger scans;
        // `turn_or_tool_settled_seq` advances only on turn appends and tool/step settlements.
        Self {
            route_ver: Tracked::version(&s.route),
            ends_ver: Tracked::version(&s.timeline_fx.ends),
            running_ver: Tracked::version(&s.running),
            starts_ver: Tracked::version(&s.queue.starts),
            sessions_ver: crate::session_cost::sessions_structural_version(s),
            find_ver: slots.try_tracked(&crate::find::FIND).map_or(0, Tracked::version),
            fork_ver: slots.try_tracked(&crate::fork::FORK).map_or(0, Tracked::version),
            jump_ver: slots.try_tracked(&crate::message_nav::JUMP).map_or(0, Tracked::version),
            rewind_ver: slots.try_tracked(&crate::rewind::REWIND).map_or(0, Tracked::version),
            transcripts_len: Tracked::untracked(&s.transcripts).len(),
            unpack_seq: s.transcript_edits.unpack_seq(),
            turn_or_tool_settled_seq: s.transcript_edits.turn_or_tool_settled_seq(),
            active_server_ver: s.checkout.version(),
        }
    }

    #[inline]
    pub(super) fn parked(self) -> ParkedFingerprint {
        ParkedFingerprint {
            active_server_ver: self.active_server_ver,
            running_ver: self.running_ver,
            sessions_ver: self.sessions_ver,
            transcripts_len: self.transcripts_len,
            unpack_seq: self.unpack_seq,
            turn_or_tool_settled_seq: self.turn_or_tool_settled_seq,
        }
    }
}

/// Explicit state machine uniting cooldown timer, wake cancellation, and verified fingerprints
/// so illegal combinations (e.g. `Armed` without a fingerprint or `CancelPending` while `Armed`)
/// cannot be represented.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DriverState {
    #[default]
    Dirty,
    /// Reset outside `poll` (`rest`) while a keyed wake was armed; must cancel `wake_key` next poll.
    CancelPending,
    Settled { fp: Fingerprint, parked_fp: ParkedFingerprint },
    Armed { due: Instant, fp: Fingerprint, parked_fp: ParkedFingerprint },
}

pub(super) enum DriverEvent {
    ResetAfterRest,
    ClearCancel,
    Completed { next_due: Option<Instant>, fp: Fingerprint, parked_fp: ParkedFingerprint },
}

pub(super) enum DriverEffect {
    None,
    WakeAfter(Duration),
    CancelWake,
}

/// Pure state transition for [`DriverState`] (never reads a clock internally).
pub(super) fn step_driver(state: &mut DriverState, event: DriverEvent, now: Instant) -> DriverEffect {
    match (*state, event) {
        (DriverState::Armed { .. } | DriverState::CancelPending, DriverEvent::ResetAfterRest) => {
            *state = DriverState::CancelPending;
            DriverEffect::None
        }
        (DriverState::Dirty | DriverState::Settled { .. }, DriverEvent::ResetAfterRest) => {
            *state = DriverState::Dirty;
            DriverEffect::None
        }
        (DriverState::CancelPending, DriverEvent::ClearCancel) => {
            *state = DriverState::Dirty;
            DriverEffect::CancelWake
        }
        (_, DriverEvent::ClearCancel) => DriverEffect::None,
        (DriverState::Armed { .. } | DriverState::CancelPending, DriverEvent::Completed { next_due: None, fp, parked_fp }) => {
            *state = DriverState::Settled { fp, parked_fp };
            DriverEffect::CancelWake
        }
        (_, DriverEvent::Completed { next_due: None, fp, parked_fp }) => {
            *state = DriverState::Settled { fp, parked_fp };
            DriverEffect::None
        }
        (_, DriverEvent::Completed { next_due: Some(due), fp, parked_fp }) => {
            *state = DriverState::Armed { due, fp, parked_fp };
            DriverEffect::WakeAfter(due.saturating_duration_since(now))
        }
    }
}

/// Parameters required to start an off-UI compression job.
pub(super) struct PackJobStart {
    pub(super) server: ServerKey,
    pub(super) session: String,
    pub(super) count: usize,
    pub(super) first_id: String,
    pub(super) last_id: String,
    pub(super) own_ver: u64,
    pub(super) cushion: usize,
    pub(super) is_active: bool,
    pub(super) rx: Receiver<ColdChunk>,
}

pub(super) struct CompletedPackJob {
    pub(super) server: ServerKey,
    pub(super) session: String,
    pub(super) count: usize,
    pub(super) first_id: String,
    pub(super) last_id: String,
    pub(super) own_ver: u64,
    pub(super) cushion: usize,
    pub(super) is_active: bool,
    pub(super) chunk: Option<ColdChunk>,
}

/// Explicit state machine for the single in-flight off-UI zstd compression job per server.
#[derive(Default)]
pub(super) enum PackJobState {
    #[default]
    Idle,
    Compressing {
        server: ServerKey,
        session: String,
        count: usize,
        first_id: String,
        last_id: String,
        own_ver: u64,
        cushion: usize,
        is_active: bool,
        rx: Receiver<ColdChunk>,
        peeked: RefCell<Option<ColdChunk>>,
    },
}

pub(super) enum PackJobEvent<'a> {
    Start(PackJobStart),
    TakeReady,
    CancelIf(&'a dyn Fn(&str) -> bool),
}

pub(super) enum PackJobEffect {
    None,
    Completed(CompletedPackJob),
}

impl PackJobState {
    #[inline]
    pub(super) fn is_compressing(&self) -> bool {
        matches!(self, Self::Compressing { .. })
    }

    /// O(1) non-destructive readiness check (peeks at most 1 finished chunk into `peeked`; also
    /// returns `true` if the worker channel disconnected so `poll_cold_pack` resets to `Idle`).
    pub(super) fn has_ready(&self) -> bool {
        match self {
            Self::Idle => false,
            Self::Compressing { rx, peeked, .. } => {
                if peeked.borrow().is_some() {
                    return true;
                }
                match rx.try_recv() {
                    Ok(chunk) => {
                        *peeked.borrow_mut() = Some(chunk);
                        true
                    }
                    Err(TryRecvError::Empty) => false,
                    Err(TryRecvError::Disconnected) => true,
                }
            }
        }
    }

    /// Pure transition function for [`PackJobState`].
    pub(super) fn step(&mut self, event: PackJobEvent<'_>) -> PackJobEffect {
        match event {
            PackJobEvent::Start(job) => {
                *self = Self::Compressing {
                    server: job.server,
                    session: job.session,
                    count: job.count,
                    first_id: job.first_id,
                    last_id: job.last_id,
                    own_ver: job.own_ver,
                    cushion: job.cushion,
                    is_active: job.is_active,
                    rx: job.rx,
                    peeked: RefCell::new(None),
                };
                PackJobEffect::None
            }
            PackJobEvent::TakeReady => {
                if !self.has_ready() {
                    return PackJobEffect::None;
                }
                match std::mem::take(self) {
                    Self::Idle => PackJobEffect::None,
                    Self::Compressing {
                        server, session, count, first_id, last_id, own_ver, cushion, is_active, rx, peeked,
                    } => {
                        let chunk = peeked.into_inner().or_else(|| rx.try_recv().ok());
                        PackJobEffect::Completed(CompletedPackJob {
                            server, session, count, first_id, last_id, own_ver, cushion, is_active, chunk,
                        })
                    }
                }
            }
            PackJobEvent::CancelIf(should_cancel) => {
                if let Self::Compressing { session, .. } = self && should_cancel(session) {
                    *self = Self::Idle;
                }
                PackJobEffect::None
            }
        }
    }
}

/// State hosted inside `session::pages::State` driving incremental 1-chunk-per-poll packing.
#[derive(Default)]
pub(in crate::session::pages) struct Driver {
    pub(super) state: DriverState,
    pub(super) job: PackJobState,
    pub(super) idle: FxHashMap<String, TabIdle>,
    #[cfg(target_arch = "wasm32")]
    pub(super) wasm_gate: WasmPackGate,
}

impl Driver {
    /// Called from `pages::State::rest` (no `tx` available): prunes evicted sessions and defers
    /// cancelling this server's `cold_pack_wake_key` to the next poll if currently armed.
    pub(in crate::session::pages) fn retain(&mut self, keep: &dyn Fn(&str) -> bool) {
        self.idle.retain(|id, _| keep(id));
        self.job.step(PackJobEvent::CancelIf(&|id| !keep(id)));
        #[cfg(target_arch = "wasm32")]
        let _ = step_wasm_pack_gate(&mut self.wasm_gate, WasmPackGateEvent::Reset);
        step_driver(&mut self.state, DriverEvent::ResetAfterRest, Instant::now());
    }

    pub(in crate::session::pages) fn forget(&mut self, id: &str) {
        self.idle.remove(id);
        self.job.step(PackJobEvent::CancelIf(&|s| s == id));
    }

    /// True while an off-UI compression job is in flight or holds an undrained completed chunk.
    #[inline]
    pub(in crate::session::pages) fn is_compressing(&self) -> bool {
        self.job.is_compressing()
    }

    /// True when an early-return calm guard (`tx.input_waiting()`, `opening`, `trace::held`)
    /// deferred a finished compression job or pending wake cancel that must be retried shortly.
    #[inline]
    pub(super) fn needs_deferred_retry(&self) -> bool {
        self.job.has_ready() || matches!(self.state, DriverState::CancelPending)
    }

    /// Non-swapping tri-state readiness probe for a parked server half (zero `Instant::now()`
    /// syscall; caller supplies `now_inst` once per poll).
    pub(in crate::session::pages) fn parked_readiness(
        &self,
        pfp: ParkedFingerprint,
        now_inst: Instant,
    ) -> ParkedReadiness {
        if self.job.is_compressing() {
            return if self.job.has_ready() { ParkedReadiness::ReadyNow } else { ParkedReadiness::Idle };
        }
        match self.state {
            DriverState::CancelPending => ParkedReadiness::ReadyNow,
            DriverState::Dirty => {
                if pfp.transcripts_len == 0 && self.idle.is_empty() {
                    ParkedReadiness::Idle
                } else {
                    ParkedReadiness::ReadyNow
                }
            }
            DriverState::Settled { parked_fp, .. } => {
                if parked_fp != pfp { ParkedReadiness::ReadyNow } else { ParkedReadiness::Idle }
            }
            DriverState::Armed { due, parked_fp, .. } => {
                if parked_fp != pfp {
                    ParkedReadiness::ReadyNow
                } else {
                    ParkedReadiness::from_instant_due(due, now_inst)
                }
            }
        }
    }

    pub(super) fn note_unpacked(&mut self, id: String, at: Instant, is_active: bool) {
        match self.idle.entry(id) {
            Entry::Occupied(mut e) => {
                *e.get_mut() = TabIdle::note_unpacked(Some(*e.get()), at, is_active);
            }
            Entry::Vacant(v) => {
                v.insert(TabIdle::note_unpacked(None, at, is_active));
            }
        }
    }

    pub(super) fn sync_idle(
        &mut self,
        transcripts: &HashMap<String, Transcript>,
        active: Option<&str>,
        active_busy: bool,
        now: Instant,
    ) {
        self.idle.retain(|id, _| transcripts.contains_key(id));
        for id in transcripts.keys() {
            let is_active = active == Some(id.as_str());
            if let Some(slot) = self.idle.get_mut(id) {
                let prev = *slot;
                let grace = prev.grace_until().filter(|&g| now < g);
                *slot = if is_active {
                    let idle_since = match prev {
                        TabIdle::Active { idle_since, .. } if !active_busy => idle_since,
                        _ => now,
                    };
                    TabIdle::Active { idle_since, grace_until: grace }
                } else {
                    let since = match prev {
                        TabIdle::Cooling { since, .. } => since,
                        _ => now,
                    };
                    TabIdle::Cooling { since, grace_until: grace }
                };
            } else {
                let next = if is_active {
                    TabIdle::Active { idle_since: now, grace_until: None }
                } else {
                    TabIdle::Cooling { since: now, grace_until: None }
                };
                self.idle.insert(id.clone(), next);
            }
        }
    }

    /// Read-only check returning `Some(now)` only when the driver needs to run, avoiding both
    /// `borrow_mut()` and `Instant::now()` on steady-state `Settled` frames.
    pub(super) fn poll_now(&self, fp: Fingerprint) -> Option<Instant> {
        if self.job.is_compressing() {
            return self.job.has_ready().then(Instant::now);
        }
        match self.state {
            DriverState::CancelPending => Some(Instant::now()),
            DriverState::Dirty => {
                (fp.transcripts_len > 0 || !self.idle.is_empty()).then(Instant::now)
            }
            DriverState::Settled { fp: last, .. } => (last != fp).then(Instant::now),
            DriverState::Armed { due, fp: last, .. } => {
                if last != fp {
                    Some(Instant::now())
                } else {
                    let now = Instant::now();
                    (now >= due).then_some(now)
                }
            }
        }
    }

    #[cfg(feature = "perf-monitor")]
    pub(super) fn timing(&self, now: Instant) -> ColdPackTiming {
        let (driver_phase, next_due_in_ms, wake_slot) = match self.state {
            DriverState::Armed { due, .. } => {
                let rem = u64::try_from(due.saturating_duration_since(now).as_millis()).unwrap_or(u64::MAX);
                ("armed", Some(rem), "synced")
            }
            DriverState::CancelPending => ("idle", None, "cancelPending"),
            DriverState::Dirty | DriverState::Settled { .. } => ("idle", None, "synced"),
        };
        let mut cooling_tracked_count = 0u64;
        let mut cooling_cooled_count = 0u64;
        let mut max_cooldown_elapsed_ms: Option<u64> = None;
        for &state in self.idle.values() {
            if let TabIdle::Cooling { since, grace_until } = state {
                cooling_tracked_count = cooling_tracked_count.saturating_add(1);
                let elapsed = now.saturating_duration_since(since);
                let ready_at = grace_until.map_or(since + BG_IDLE, |g| (since + BG_IDLE).max(g));
                if now >= ready_at {
                    cooling_cooled_count = cooling_cooled_count.saturating_add(1);
                }
                let ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
                max_cooldown_elapsed_ms = Some(max_cooldown_elapsed_ms.map_or(ms, |prev| prev.max(ms)));
            }
        }
        ColdPackTiming {
            cooldown_ms: BG_IDLE.as_millis() as u64,
            chunk_pace_ms: CHUNK_PACE.as_millis() as u64,
            keep_tail_messages: BG_KEEP_TAIL as u64,
            min_pack_extra_messages: BG_MIN_PACK_EXTRA as u64,
            driver_phase,
            wake_slot,
            next_due_in_ms,
            cooling_tracked_count,
            cooling_cooled_count,
            max_cooldown_elapsed_ms,
        }
    }
}
