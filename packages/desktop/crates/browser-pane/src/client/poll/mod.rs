//! Sidecar inbox polling and `EngineMsg` dispatch for [`BrowserHost`].

mod cdp;
mod dispatch;
mod visibility;

pub(crate) use cdp::CdpEventBarrier;

use std::cell::RefCell;
use std::sync::Arc;
use std::time::Duration;

use crate::installer::EngineStatus;
#[cfg(feature = "engine")]
use crate::machine::LiveStage;
#[cfg(feature = "engine")]
use crate::machine::EngineEvent;
use crate::machine::{EnginePhase, SharedEngine};
use crate::protocol::EngineMsg;

use super::{BrowserHost, BrowserTab};

fn shared_status_eq(s: &SharedEngine, other: &EngineStatus) -> bool {
    match (s.phase(), other) {
        (EnginePhase::Disconnected(st) | EnginePhase::Captured { status: st, .. }, o) => st == o,
        #[cfg(feature = "engine")]
        (EnginePhase::Connected { stage: LiveStage::Ready, .. }, EngineStatus::Ready)
        | (
            EnginePhase::RetryFresh
            | EnginePhase::Connected { stage: LiveStage::Connecting, .. },
            EngineStatus::Connecting,
        ) => true,
        #[cfg(feature = "engine")]
        _ => s.status() == *other,
    }
}

/// Per-frame sidecar message slice caps when a waker is installed so bursts yield cleanly to render
/// without stacking fresh budgets across same-frame multi-polls (`pollN = 1..=3`).
const MAX_MSGS_PER_POLL: usize = 64;
/// Matches `opencode_runtime::machines::stream_slice::STREAM_SLICE` (`800 µs`).
const POLL_SLICE_BUDGET: Duration = Duration::from_micros(800);
/// Shrink hysteresis thresholds for bounded transient queues.
const HELD_SHRINK_THRESHOLD: usize = 8;
/// Bounded per-thread table of active window frame slices (zero heap allocation).
const MAX_SLICE_HOSTS: usize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PollFlags(u8);

/// Explicit per-host frame-shared slice state across same-frame multi-polls (`pollN = 1..=3`),
/// keyed by `frame_clock_bits` (`Tx::clock().to_bits()`).
///
/// Mirrors `StreamSliceState`: guarantees at least one message of forward progress per frame while
/// sharing [`POLL_SLICE_BUDGET`] and [`MAX_MSGS_PER_POLL`] across re-polls and re-arming
/// `message_waker` at most once per frame when yielding with mail still pending.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum FrameSliceState {
    #[default]
    Idle,
    /// Active frame slice with no pending-mail wake armed yet for `frame_clock_bits`.
    Open {
        frame_clock_bits: u64,
        spent: Duration,
        items: usize,
    },
    /// Exhausted frame slice that already armed `message_waker` once for `frame_clock_bits`.
    YieldedArmed {
        frame_clock_bits: u64,
        spent: Duration,
        items: usize,
    },
}

impl FrameSliceState {
    #[inline]
    fn totals(self) -> (Duration, usize) {
        match self {
            Self::Idle => (Duration::ZERO, 0),
            Self::Open { spent, items, .. } | Self::YieldedArmed { spent, items, .. } => {
                (spent, items)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameSliceEvent {
    Enter {
        frame_clock_bits: u64,
    },
    Yielded {
        frame_clock_bits: u64,
        spent: Duration,
        items: usize,
    },
    Finished {
        frame_clock_bits: u64,
        spent: Duration,
        items: usize,
    },
    /// An unshared `poll_slice()` ran and may have consumed a previously armed wake.
    UnsharedPoll,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameSliceEffect {
    None,
    RearmWakeOnce,
}

fn step_frame_slice(state: &mut FrameSliceState, event: FrameSliceEvent) -> FrameSliceEffect {
    match (*state, event) {
        (
            FrameSliceState::Open { frame_clock_bits: prev, .. }
            | FrameSliceState::YieldedArmed { frame_clock_bits: prev, .. },
            FrameSliceEvent::Enter { frame_clock_bits },
        ) if prev == frame_clock_bits => FrameSliceEffect::None,
        (_, FrameSliceEvent::Enter { frame_clock_bits }) => {
            *state = FrameSliceState::Open {
                frame_clock_bits,
                spent: Duration::ZERO,
                items: 0,
            };
            FrameSliceEffect::None
        }
        (
            FrameSliceState::YieldedArmed { frame_clock_bits: prev, .. },
            FrameSliceEvent::Yielded { frame_clock_bits, spent, items },
        ) if prev == frame_clock_bits => {
            *state = FrameSliceState::YieldedArmed { frame_clock_bits, spent, items };
            FrameSliceEffect::None
        }
        (_, FrameSliceEvent::Yielded { frame_clock_bits, spent, items }) => {
            *state = FrameSliceState::YieldedArmed { frame_clock_bits, spent, items };
            FrameSliceEffect::RearmWakeOnce
        }
        (
            FrameSliceState::YieldedArmed { frame_clock_bits: prev, .. },
            FrameSliceEvent::Finished { frame_clock_bits, spent, items },
        ) if prev == frame_clock_bits => {
            *state = FrameSliceState::YieldedArmed { frame_clock_bits, spent, items };
            FrameSliceEffect::None
        }
        (_, FrameSliceEvent::Finished { frame_clock_bits, spent, items }) => {
            *state = FrameSliceState::Open { frame_clock_bits, spent, items };
            FrameSliceEffect::None
        }
        (
            FrameSliceState::YieldedArmed { frame_clock_bits, spent, items },
            FrameSliceEvent::UnsharedPoll,
        ) => {
            *state = FrameSliceState::Open { frame_clock_bits, spent, items };
            FrameSliceEffect::None
        }
        (_, FrameSliceEvent::UnsharedPoll) => FrameSliceEffect::None,
    }
}

struct FrameSliceTable {
    entries: [(usize, FrameSliceState); MAX_SLICE_HOSTS],
    next_evict: usize,
}

thread_local! {
    /// Per-`BrowserHost` frame slice table keyed by `Arc::as_ptr(&self.shared).addr()` (matching
    /// `surface/ime.rs`) without inflating `BrowserHost`'s layout. Never borrowed across message
    /// dispatch or waker callbacks.
    static FRAME_SLICES: RefCell<FrameSliceTable> = const {
        RefCell::new(FrameSliceTable {
            entries: [(0, FrameSliceState::Idle); MAX_SLICE_HOSTS],
            next_evict: 0,
        })
    };
}

fn load_frame_slice(host_key: usize) -> FrameSliceState {
    FRAME_SLICES.with_borrow(|table| {
        for &(key, state) in &table.entries {
            if key == host_key {
                return state;
            }
        }
        FrameSliceState::Idle
    })
}

fn store_frame_slice(host_key: usize, state: FrameSliceState) {
    FRAME_SLICES.with_borrow_mut(|table| {
        for entry in &mut table.entries {
            if entry.0 == host_key || entry.0 == 0 {
                *entry = (host_key, state);
                return;
            }
        }
        let slot = table.next_evict;
        table.entries[slot] = (host_key, state);
        table.next_evict = (slot + 1) % MAX_SLICE_HOSTS;
    });
}

fn note_unshared_poll(host_key: usize) {
    FRAME_SLICES.with_borrow_mut(|table| {
        for entry in &mut table.entries {
            if entry.0 == host_key {
                let _ = step_frame_slice(&mut entry.1, FrameSliceEvent::UnsharedPoll);
                return;
            }
        }
    });
}

/// Explicit batching and wake re-arm state machine for one bounded `BrowserHost::poll_slice` pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PollBatchState {
    Active { processed: usize },
    Drained { processed: usize },
    Yielded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PollBatchEvent {
    Handled,
    Empty,
    BudgetReached { more_pending: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PollBatchEffect {
    Continue,
    Stop,
    RearmWakeOnce,
}

fn step_poll_batch(state: &mut PollBatchState, event: PollBatchEvent) -> PollBatchEffect {
    match (*state, event) {
        (PollBatchState::Active { processed }, PollBatchEvent::Handled) => {
            *state = PollBatchState::Active { processed: processed.saturating_add(1) };
            PollBatchEffect::Continue
        }
        (PollBatchState::Active { processed }, PollBatchEvent::Empty) => {
            *state = PollBatchState::Drained { processed };
            PollBatchEffect::Stop
        }
        (PollBatchState::Active { .. }, PollBatchEvent::BudgetReached { more_pending: true }) => {
            *state = PollBatchState::Yielded;
            PollBatchEffect::RearmWakeOnce
        }
        (
            PollBatchState::Active { processed },
            PollBatchEvent::BudgetReached { more_pending: false },
        ) => {
            *state = PollBatchState::Drained { processed };
            PollBatchEffect::Stop
        }
        (PollBatchState::Drained { .. } | PollBatchState::Yielded, _) => PollBatchEffect::Stop,
    }
}

impl BrowserTab {
    /// Last viewport `(width_pt, height_pt, scale)` sent to the engine when not device-emulated.
    pub fn laid_viewport(&self) -> Option<(f32, f32, f32)> {
        self.sent_resize.filter(|_| self.device.is_none())
    }
}

impl BrowserHost {
    #[inline]
    fn shared_status_quiet(&self) -> bool {
        let snap = self.shared_probe.load();
        if snap.needs_fresh {
            return false;
        }
        if snap.status_seq == self.last_polled_seq.get() {
            return true;
        }
        self.shared_status_quiet_slow()
    }

    #[cold]
    #[inline(never)]
    fn shared_status_quiet_slow(&self) -> bool {
        let s = self.lock_shared();
        #[cfg(feature = "engine")]
        let needs_fresh = s.needs_fresh_spawn();
        #[cfg(not(feature = "engine"))]
        let needs_fresh = false;
        let quiet = !needs_fresh && shared_status_eq(&s, &self.last_polled_status);
        if quiet {
            self.last_polled_seq.set(s.status_seq());
        }
        quiet
    }

    /// Whether poll would find nothing to do: no message, no download to connect for, and the
    /// status as last polled. Lock-free on the common quiet path.
    pub fn quiet(&self) -> bool {
        if !self.held.borrow().is_empty()
            || !self.pending_opens.is_empty()
            || self.software_downgrade_pending.load(std::sync::atomic::Ordering::Acquire)
        {
            return false;
        }
        if let Ok(msg) = self.inbox_rx.try_recv() {
            self.held.borrow_mut().push(msg);
            return false;
        }
        self.shared_status_quiet()
            && self
                .extensions
                .filter_gate
                .deadline()
                .is_none_or(|d| rune::time::Instant::now() < d)
    }

    /// Lock-free fast-path poll probe returning `(is_quiet, is_connected, is_ready)` using the
    /// caller's `now`. Acquires the shared-engine mutex only when `status_seq` moved since the
    /// last verified quiet/polled status.
    pub fn quiet_snapshot(&self, now: rune::time::Instant) -> (bool, bool, bool) {
        let mut has_mail = !self.held.borrow().is_empty() || !self.pending_opens.is_empty();
        if !has_mail && let Ok(msg) = self.inbox_rx.try_recv() {
            self.held.borrow_mut().push(msg);
            has_mail = true;
        }
        let snap = self.shared_probe.load();
        if has_mail
            || snap.needs_fresh
            || self.software_downgrade_pending.load(std::sync::atomic::Ordering::Acquire)
            || self.extensions.filter_gate.deadline().is_some_and(|d| now >= d)
        {
            return (false, snap.connected, snap.ready);
        }
        if snap.status_seq == self.last_polled_seq.get() {
            return (true, snap.connected, snap.ready);
        }
        self.quiet_snapshot_slow()
    }

    #[cold]
    #[inline(never)]
    fn quiet_snapshot_slow(&self) -> (bool, bool, bool) {
        let s = self.lock_shared();
        #[cfg(feature = "engine")]
        let needs_fresh = s.needs_fresh_spawn();
        #[cfg(not(feature = "engine"))]
        let needs_fresh = false;
        let quiet = !needs_fresh && shared_status_eq(&s, &self.last_polled_status);
        if quiet {
            self.last_polled_seq.set(s.status_seq());
        }
        (quiet, s.is_connected(), s.is_ready())
    }

    /// Lock-free `(is_connected, is_ready)` probe from the shared engine's atomic status mirror.
    #[inline]
    pub fn engine_state_flags(&self) -> (bool, bool) {
        let snap = self.shared_probe.load();
        (snap.connected, snap.ready)
    }

    /// Lock-free monotonic counter bumped on every shared-engine state machine step.
    #[inline]
    pub fn status_seq(&self) -> u64 {
        self.shared_probe.status_seq()
    }

    /// Monotonic counter bumped on `client`-module tab list and non-cursor tab metadata mutations
    /// (excludes cursor-only snapshots, wheel-scroll deferral, and `preview`/`find` helpers).
    #[inline]
    pub fn tabs_seq(&self) -> u64 {
        self.tabs_seq
    }

    #[inline]
    pub(crate) fn bump_tabs_seq(&mut self) {
        self.tabs_seq = self.tabs_seq.wrapping_add(1);
    }

    /// Lock-free monotonic epoch bumped whenever a connected or ready engine disconnects.
    #[inline]
    pub fn renderer_epoch(&self) -> u64 {
        self.shared_probe.renderer_epoch()
    }

    /// Advisory deadline for the startup DNR extension filter gate, if currently waiting.
    #[inline]
    pub fn filter_gate_deadline(&self) -> Option<rune::time::Instant> {
        self.extensions.filter_gate.deadline()
    }

    /// Re-arms the installed message waker once when bounded downstream work remains pending.
    pub fn rearm_message_waker(&self) {
        if let Some(wake) = self.message_waker() {
            wake();
        }
    }

    /// Dequeues strictly one message (buffered peek first, then sidecar inbox) via exclusive
    /// `RefCell::get_mut` access so bursts never drain unboundedly or pay `RefCell` borrow traffic.
    fn dequeue_one(&mut self) -> Option<(u64, EngineMsg)> {
        let held = self.held.get_mut();
        let msg = if held.is_empty() { None } else { Some(held.remove(0)) };
        if held.is_empty() && held.capacity() > HELD_SHRINK_THRESHOLD {
            held.shrink_to(0);
        }
        msg.or_else(|| self.inbox_rx.try_recv().ok())
    }

    /// Peeks at most one message from `inbox_rx` into `held` to confirm whether work truly
    /// remains before re-arming the waker (zero idle wakeups).
    fn has_more_mail(&mut self) -> bool {
        let held = self.held.get_mut();
        if !held.is_empty() {
            return true;
        }
        if let Ok(msg) = self.inbox_rx.try_recv() {
            held.push(msg);
            return true;
        }
        false
    }

    /// Visible UI metadata, tab list, prompt, or extension state changed (requires view commit).
    pub const POLL_UI_CHANGED: u8 = 1 << 0;
    /// At least one `EngineMsg::CdpResponse` arrived (UI commits only when UI CDP waiters exist).
    pub const POLL_CDP_RESPONSES: u8 = 1 << 1;
    /// At least one `EngineMsg::CdpEvent` was queued for `browser_rpc` dispatch.
    pub const POLL_CDP_EVENTS: u8 = 1 << 2;
    /// Non-CDP host state (tabs, residency, status, prompts, extensions, opens) was mutated.
    pub const POLL_HOST_MUTATED: u8 = 1 << 3;
    /// Slice yielded at count or wall-time budget with more mail pending (waker re-armed once).
    pub const POLL_YIELDED: u8 = 1 << 4;

    /// Processes a bounded slice of sidecar messages; returns `true` when visible UI metadata or
    /// CDP responses landed. Prefer `poll_slice` when distinguishing CDP-only bursts.
    pub fn poll(&mut self) -> bool {
        let flags = self.poll_slice();
        (flags & (Self::POLL_UI_CHANGED | Self::POLL_CDP_RESPONSES)) != 0
    }

    #[inline]
    fn slice_host_key(&self) -> usize {
        Arc::as_ptr(&self.shared).addr()
    }

    /// Processes incoming sidecar messages under BOTH count (`MAX_MSGS_PER_POLL`) and wall-time
    /// (`POLL_SLICE_BUDGET`) budgets covering dequeue and handler work, re-arming the existing
    /// `message_waker` once when additional mail remains. Returns `POLL_*` bitflags.
    ///
    /// Uses an unshared per-call slice budget for callers without a frame clock (such as
    /// `message_waker` quiet polls). Prefer [`Self::poll_slice_for_frame`] inside frame ticks.
    pub fn poll_slice(&mut self) -> u8 {
        self.poll_slice_inner(None)
    }

    /// Processes incoming sidecar messages while sharing `MAX_MSGS_PER_POLL` and
    /// `POLL_SLICE_BUDGET` across same-frame re-polls keyed by `frame_clock_bits` (typically
    /// `tx.clock().to_bits()`).
    ///
    /// Guarantees at least one message per frame for forward progress when a waker is installed,
    /// re-arms `message_waker` at most once per frame when yielding with mail still pending, and
    /// drains unboundedly when no waker is installed so headless callers never starve.
    pub fn poll_slice_for_frame(&mut self, frame_clock_bits: u64) -> u8 {
        self.poll_slice_inner(Some(frame_clock_bits))
    }

    fn poll_slice_inner(&mut self, frame_clock_bits: Option<u64>) -> u8 {
        let started = rune::time::Instant::now();
        let had_pending_opens = !self.pending_opens.is_empty();
        let (flushed, _) = self.tick_extensions(started);
        let mut flags = PollFlags(0);
        if flushed {
            flags.0 |= Self::POLL_UI_CHANGED | Self::POLL_HOST_MUTATED;
        }
        if had_pending_opens {
            flags.0 |= Self::POLL_HOST_MUTATED;
            self.flush_pending_opens();
        }
        let has_waker = self.message_waker.is_some() || self.waker.is_some();
        let shared_frame = if has_waker { frame_clock_bits } else { None };
        let mut frame_slice = match shared_frame {
            Some(bits) => {
                let mut state = load_frame_slice(self.slice_host_key());
                let _ = step_frame_slice(
                    &mut state,
                    FrameSliceEvent::Enter { frame_clock_bits: bits },
                );
                state
            }
            None => {
                if has_waker {
                    note_unshared_poll(self.slice_host_key());
                }
                FrameSliceState::Idle
            }
        };
        let (prior_spent, prior_items) = frame_slice.totals();
        let mut spent = prior_spent;
        let mut batch = PollBatchState::Active { processed: 0 };
        let mut current_gen: Option<u64> = None;
        loop {
            if let PollBatchState::Active { processed } = batch
                && has_waker
            {
                let frame_items = prior_items.saturating_add(processed);
                let budget_hit = frame_items > 0
                    && (frame_items >= MAX_MSGS_PER_POLL
                        || prior_spent >= POLL_SLICE_BUDGET
                        || {
                            spent = prior_spent.saturating_add(started.elapsed());
                            spent >= POLL_SLICE_BUDGET
                        });
                if budget_hit {
                    let more_pending = self.has_more_mail();
                    if step_poll_batch(&mut batch, PollBatchEvent::BudgetReached { more_pending })
                        == PollBatchEffect::RearmWakeOnce
                    {
                        flags.0 |= Self::POLL_YIELDED;
                        let total_spent = if spent >= POLL_SLICE_BUDGET {
                            spent
                        } else {
                            prior_spent.saturating_add(started.elapsed())
                        };
                        let should_rearm = match shared_frame {
                            Some(bits) => match step_frame_slice(
                                &mut frame_slice,
                                FrameSliceEvent::Yielded {
                                    frame_clock_bits: bits,
                                    spent: total_spent,
                                    items: frame_items,
                                },
                            ) {
                                FrameSliceEffect::RearmWakeOnce => true,
                                FrameSliceEffect::None => false,
                            },
                            None => true,
                        };
                        if should_rearm {
                            self.rearm_message_waker();
                        }
                    }
                    break;
                }
            }
            let Some((engine_gen, msg)) = self.dequeue_one() else {
                let _ = step_poll_batch(&mut batch, PollBatchEvent::Empty);
                break;
            };
            // Keep `lock_shared()` strictly scoped so it is never held across `dispatch_engine_msg`.
            let live_gen = *current_gen.get_or_insert_with(|| {
                let s = self.lock_shared();
                s.generation
            });
            if engine_gen == live_gen {
                let is_ready = matches!(msg, EngineMsg::Ready { .. });
                self.dispatch_engine_msg(engine_gen, msg, &mut flags);
                if is_ready {
                    current_gen = None;
                }
            }
            let _ = step_poll_batch(&mut batch, PollBatchEvent::Handled);
        }
        if let Some(bits) = shared_frame {
            if let PollBatchState::Active { processed } | PollBatchState::Drained { processed } =
                batch
            {
                let total_spent = if spent >= POLL_SLICE_BUDGET {
                    spent
                } else {
                    prior_spent.saturating_add(started.elapsed())
                };
                let _ = step_frame_slice(
                    &mut frame_slice,
                    FrameSliceEvent::Finished {
                        frame_clock_bits: bits,
                        spent: total_spent,
                        items: prior_items.saturating_add(processed),
                    },
                );
            }
            store_frame_slice(self.slice_host_key(), frame_slice);
        }
        self.poll_engine_lifecycle(&mut flags);
        flags.0
    }

    fn poll_engine_lifecycle(&mut self, flags: &mut PollFlags) {
        #[cfg(feature = "engine")]
        self.check_for_update_once();
        let probe = self.shared_probe.load();
        #[cfg(feature = "engine")]
        let downgrade_pending =
            self.software_downgrade_pending.load(std::sync::atomic::Ordering::Acquire);
        #[cfg(not(feature = "engine"))]
        let downgrade_pending = false;
        let disconnected_idle = self.pending_opens.is_empty()
            && !self.has_engine_tabs()
            && !matches!(self.last_polled_status, EngineStatus::Failed(_) | EngineStatus::Unsupported);
        if !probe.needs_fresh
            && !downgrade_pending
            && probe.status_seq == self.last_polled_seq.get()
            && (probe.connected || disconnected_idle)
        {
            return;
        }
        #[cfg(feature = "engine")]
        let (mut seq, needs_fresh, mut connected, mut status) = {
            let s = self.lock_shared();
            (s.status_seq(), s.needs_fresh_spawn(), s.is_connected(), s.status())
        };
        #[cfg(not(feature = "engine"))]
        let (mut seq, mut connected, mut status) = {
            let s = self.lock_shared();
            (s.status_seq(), s.is_connected(), s.status())
        };
        #[cfg(feature = "engine")]
        let mut still_needs_fresh = false;
        #[cfg(feature = "engine")]
        if needs_fresh {
            self.software_downgrade_pending.store(false, std::sync::atomic::Ordering::Release);
            flags.0 |= Self::POLL_HOST_MUTATED;
            if self.has_engine_tabs() {
                self.requeue_tabs();
                self.connect_fresh();
            } else {
                let mut s = self.lock_shared();
                s.step(EngineEvent::Shutdown);
                drop(s);
                self.preview_chunk_budget.reset_all();
            }
            (seq, still_needs_fresh, connected, status) = {
                let s = self.lock_shared();
                (s.status_seq(), s.needs_fresh_spawn(), s.is_connected(), s.status())
            };
        } else if self.software_downgrade_pending.swap(false, std::sync::atomic::Ordering::AcqRel)
            && self.prefers_software_frames()
            && connected
            && matches!(self.caps, crate::machine::EngineCaps::Known { software_frames: false, .. })
        {
            self.restart_engine_for_software_frames(flags);
            (seq, still_needs_fresh, connected, status) = {
                let s = self.lock_shared();
                (s.status_seq(), s.needs_fresh_spawn(), s.is_connected(), s.status())
            };
        }
        // An idle engine exited right as a new tab opened (before it could confirm it), or a
        // download finished while a tab waited for it: requeue unconfirmed tabs and reconnect.
        let mut reconnected = false;
        if !connected && status == EngineStatus::Installed && self.has_engine_tabs() {
            flags.0 |= Self::POLL_HOST_MUTATED;
            self.requeue_tabs();
            self.ensure_connected();
            reconnected = true;
        } else if !self.pending_opens.is_empty()
            && !connected
            && matches!(
                status,
                EngineStatus::Installed
                    | EngineStatus::Ready
                    | EngineStatus::Downloading { .. }
                    | EngineStatus::Verifying
                    | EngineStatus::Paused(_)
            )
        {
            flags.0 |= Self::POLL_HOST_MUTATED;
            self.ensure_connected();
            reconnected = true;
        }
        if reconnected {
            let s = self.lock_shared();
            seq = s.status_seq();
            #[cfg(feature = "engine")]
            {
                still_needs_fresh = s.needs_fresh_spawn();
            }
            connected = s.is_connected();
            status = s.status();
        }
        if matches!(status, EngineStatus::Failed(_) | EngineStatus::Unsupported)
            && (!self.pending_opens.is_empty() || self.tabs.iter().any(|t| t.loading || t.residency.is_waking()))
        {
            self.clear_pending_on_engine_failure();
            flags.0 |= Self::POLL_UI_CHANGED;
            flags.0 |= Self::POLL_HOST_MUTATED;
        }
        if status != self.last_polled_status {
            if !connected {
                self.clear_prompts_on_disconnect();
            }
            self.last_polled_status = status;
            flags.0 |= Self::POLL_UI_CHANGED;
            flags.0 |= Self::POLL_HOST_MUTATED;
        }
        #[cfg(feature = "engine")]
        if !still_needs_fresh {
            self.last_polled_seq.set(seq);
        }
        #[cfg(not(feature = "engine"))]
        self.last_polled_seq.set(seq);
    }

    /// One-shot restart of an accelerated sidecar into `--cpu-frames` software OSR mode when
    /// Rune settles on a software tier after an accelerated engine was already spawned or reused.
    #[cfg(feature = "engine")]
    fn restart_engine_for_software_frames(&mut self, flags: &mut PollFlags) {
        if self.software_restart_done || !self.prefers_software_frames() {
            return;
        }
        self.software_restart_done = true;
        self.caps = crate::machine::EngineCaps::Unknown;
        flags.0 |= Self::POLL_HOST_MUTATED | Self::POLL_UI_CHANGED;
        self.shutdown_sidecar();
        if self.has_engine_tabs() || !self.pending_opens.is_empty() {
            self.requeue_tabs();
            self.connect_fresh();
        }
    }

    /// Stops pending/loading spinners and waking residency once the engine is unavailable or
    /// failed so tabs never stay stuck in `loading = true` and `quiet()` settles cleanly.
    fn clear_pending_on_engine_failure(&mut self) {
        let now = rune::time::Instant::now();
        let mut changed = false;
        for (tab_id, url) in std::mem::take(&mut self.pending_opens) {
            if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id)
                && !url.is_empty()
                && (t.url.is_empty() || t.url == "about:blank")
            {
                t.url = url;
                changed = true;
            }
        }
        for t in &mut self.tabs {
            if t.loading {
                t.loading = false;
                changed = true;
            }
            if t.residency.is_waking() {
                crate::residency::step(
                    &mut t.residency,
                    crate::residency::ResidencyEvent::WakeFailed { now },
                );
                changed = true;
            }
        }
        if changed {
            self.bump_tabs_seq();
        }
    }
}
