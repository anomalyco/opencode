//! A write-behind buffer, ported from Desktop's `packages/desktop/src/main/storage/write-behind-machine.ts`
//! (lines 9-214): rows wait in `Scheduled` for the timer, are written in one batch in
//! `Flushing`, and go back to `Scheduled` with a longer delay when the write fails, so no
//! acknowledged row is left without a pending write. The [`Attempt`] names the current timer
//! and write; a result for another attempt is stale.

use std::hash::Hash;

use indexmap::IndexMap;
use rune_core::machine::{Attempt, Effects, Seq};

/// A run of failed writes backs off up to `2 ** 6 = 64` times the base delay (`:2`).
pub const MAX_RETRY_EXPONENT: u32 = 6;

/// Whether an in-flight flush keeps the buffer open, immediately flushes queued rows once
/// settled, or closes the buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlushGoal {
    KeepOpen,
    FlushAgain,
    Close,
}

/// Boxed payload for [`WriteBehindState::Scheduled`].
#[derive(Debug)]
pub struct Scheduled<K, V> {
    pub pending: IndexMap<K, V>,
    pub attempt: Attempt,
    /// Consecutive failed writes, for the retry backoff.
    pub failures: u32,
}

/// Boxed payload for [`WriteBehindState::Flushing`].
#[derive(Debug)]
pub struct Flushing<K, V> {
    pub in_flight: IndexMap<K, V>,
    /// Rows set while the batch is written; they win over `in_flight` for the same key.
    pub queued: IndexMap<K, V>,
    pub attempt: Attempt,
    pub failures: u32,
    /// Whether the buffer closes once this write settles.
    pub goal: FlushGoal,
}

#[derive(Debug, Default)]
pub enum WriteBehindState<K, V> {
    #[default]
    Idle,
    Scheduled(Box<Scheduled<K, V>>),
    Flushing(Box<Flushing<K, V>>),
    Closed,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<WriteBehindState<String, String>>() == 16);

/// Which rows a [WriteBehindEvent::Drop] strips.
pub type Matcher<K, V> = Box<dyn Fn(&K, &V) -> bool>;

pub enum WriteBehindEvent<K, V> {
    Set { key: K, value: V },
    /// Strips the rows `drop` matches from what waits and what is being written, so a cleared
    /// row never comes back when a failed batch is queued again (`:92-100, 135-142`).
    Drop(Matcher<K, V>),
    TimerFired { attempt: Attempt },
    FlushRequested,
    CloseRequested,
    WriteSucceeded { attempt: Attempt },
    WriteFailed { attempt: Attempt, error: String },
}

#[derive(Debug)]
pub enum WriteBehindEffect<K, V> {
    /// Replaces the armed timer, if any.
    ArmTimer { attempt: Attempt, delay_ms: u64 },
    CancelTimer,
    WriteBatch { attempt: Attempt, batch: IndexMap<K, V> },
    ReportError(String),
    /// A row set after closing began: the caller must not acknowledge it.
    RejectClosed,
}

enum Phase {
    Idle,
    Closed,
    Scheduled { attempt: Attempt, failures: u32 },
    Flushing { attempt: Attempt, goal: FlushGoal, queued_empty: bool },
}

enum ControlEvent {
    TimerFired(Attempt),
    FlushRequested,
    CloseRequested,
    WriteSucceeded(Attempt),
    WriteFailed { attempt: Attempt, error: String },
}

enum Transition {
    Keep,
    SetGoal(FlushGoal),
    ToClosed(Option<String>),
    ToIdle,
    FlushPending { attempt: Attempt, failures: u32, goal: FlushGoal },
    FlushQueued { attempt: Attempt, goal: FlushGoal },
    ScheduleQueued { attempt: Attempt, delay_ms: u64 },
    RetryMerged(String),
}

#[inline(never)]
fn plan_control(seq: &mut Seq, phase: Phase, event: ControlEvent, delay_ms: u64) -> Transition {
    match (phase, event) {
        (Phase::Idle, ControlEvent::CloseRequested) => Transition::ToClosed(None),
        (Phase::Scheduled { attempt, failures }, ControlEvent::TimerFired(fired)) if fired == attempt => {
            Transition::FlushPending { attempt: seq.next(), failures, goal: FlushGoal::KeepOpen }
        }
        (Phase::Scheduled { failures, .. }, ControlEvent::FlushRequested) => {
            Transition::FlushPending { attempt: seq.next(), failures, goal: FlushGoal::KeepOpen }
        }
        (Phase::Scheduled { failures, .. }, ControlEvent::CloseRequested) => {
            Transition::FlushPending { attempt: seq.next(), failures, goal: FlushGoal::Close }
        }
        (Phase::Flushing { goal: FlushGoal::KeepOpen, .. }, ControlEvent::FlushRequested) => {
            Transition::SetGoal(FlushGoal::FlushAgain)
        }
        (Phase::Flushing { .. }, ControlEvent::CloseRequested) => Transition::SetGoal(FlushGoal::Close),
        (Phase::Flushing { attempt, goal, queued_empty }, ControlEvent::WriteSucceeded(done)) if done == attempt => {
            match (goal, queued_empty) {
                (FlushGoal::Close, true) => Transition::ToClosed(None),
                (FlushGoal::KeepOpen | FlushGoal::FlushAgain, true) => Transition::ToIdle,
                (FlushGoal::Close, false) => Transition::FlushQueued { attempt: seq.next(), goal: FlushGoal::Close },
                (FlushGoal::FlushAgain, false) => {
                    Transition::FlushQueued { attempt: seq.next(), goal: FlushGoal::KeepOpen }
                }
                (FlushGoal::KeepOpen, false) => Transition::ScheduleQueued { attempt: seq.next(), delay_ms },
            }
        }
        (Phase::Flushing { attempt, goal, .. }, ControlEvent::WriteFailed { attempt: done, error })
            if done == attempt =>
        {
            // The database is closing with the app; there is no later write to retry with.
            if goal == FlushGoal::Close {
                Transition::ToClosed(Some(error))
            } else {
                Transition::RetryMerged(error)
            }
        }
        _ => Transition::Keep,
    }
}

#[inline(never)]
fn plan_retry(seq: &mut Seq, failures: u32, delay_ms: u64, merged_empty: bool) -> Option<(Attempt, u64, u32)> {
    if merged_empty {
        return None;
    }
    let attempt = seq.next();
    let backoff = delay_ms.saturating_mul(1 << failures.min(MAX_RETRY_EXPONENT));
    Some((attempt, backoff, failures + 1))
}

pub fn step<K: Hash + Eq + Clone, V: Clone>(seq: &mut Seq, state: &mut WriteBehindState<K, V>, event: WriteBehindEvent<K, V>, delay_ms: u64) -> Effects<WriteBehindEffect<K, V>> {
    let control = match event {
        WriteBehindEvent::Set { key, value } => return apply_set(seq, state, key, value, delay_ms),
        WriteBehindEvent::Drop(matches) => return apply_drop(state, matches),
        WriteBehindEvent::TimerFired { attempt } => ControlEvent::TimerFired(attempt),
        WriteBehindEvent::FlushRequested => ControlEvent::FlushRequested,
        WriteBehindEvent::CloseRequested => ControlEvent::CloseRequested,
        WriteBehindEvent::WriteSucceeded { attempt } => ControlEvent::WriteSucceeded(attempt),
        WriteBehindEvent::WriteFailed { attempt, error } => ControlEvent::WriteFailed { attempt, error },
    };
    let phase = match &*state {
        WriteBehindState::Idle => Phase::Idle,
        WriteBehindState::Closed => Phase::Closed,
        WriteBehindState::Scheduled(s) => Phase::Scheduled { attempt: s.attempt, failures: s.failures },
        WriteBehindState::Flushing(f) => {
            Phase::Flushing { attempt: f.attempt, goal: f.goal, queued_empty: f.queued.is_empty() }
        }
    };
    match plan_control(seq, phase, control, delay_ms) {
        Transition::Keep => Effects::none(),
        Transition::SetGoal(goal) => {
            if let WriteBehindState::Flushing(f) = state { f.goal = goal; }
            Effects::none()
        }
        Transition::ToClosed(error) => {
            *state = WriteBehindState::Closed;
            error.map_or_else(Effects::none, |e| Effects::one(WriteBehindEffect::ReportError(e)))
        }
        Transition::ToIdle => {
            *state = WriteBehindState::Idle;
            Effects::none()
        }
        Transition::FlushPending { attempt, failures, goal } => {
            let WriteBehindState::Scheduled(s) = std::mem::take(state) else { return Effects::none() };
            let Scheduled { pending, .. } = *s;
            start_flush(state, pending, attempt, failures, goal, true)
        }
        Transition::FlushQueued { attempt, goal } => {
            let WriteBehindState::Flushing(f) = std::mem::take(state) else { return Effects::none() };
            let Flushing { queued, .. } = *f;
            start_flush(state, queued, attempt, 0, goal, false)
        }
        Transition::ScheduleQueued { attempt, delay_ms } => {
            let WriteBehindState::Flushing(f) = std::mem::take(state) else { return Effects::none() };
            let Flushing { queued, .. } = *f;
            *state = WriteBehindState::Scheduled(Box::new(Scheduled { pending: queued, attempt, failures: 0 }));
            Effects::one(WriteBehindEffect::ArmTimer { attempt, delay_ms })
        }
        Transition::RetryMerged(error) => {
            let WriteBehindState::Flushing(f) = std::mem::take(state) else { return Effects::none() };
            let report = WriteBehindEffect::ReportError(error);
            // The caller already saw these rows saved, so they are written again; rows set since then win.
            let Flushing { mut in_flight, queued, failures, .. } = *f;
            in_flight.extend(queued);
            match plan_retry(seq, failures, delay_ms, in_flight.is_empty()) {
                None => Effects::one(report),
                Some((attempt, backoff, next_failures)) => {
                    *state = WriteBehindState::Scheduled(Box::new(Scheduled {
                        pending: in_flight,
                        attempt,
                        failures: next_failures,
                    }));
                    // The retry is armed before the error is reported (`:174-180`).
                    Effects::two(WriteBehindEffect::ArmTimer { attempt, delay_ms: backoff }, report)
                }
            }
        }
    }
}

fn apply_set<K: Hash + Eq, V>(seq: &mut Seq, state: &mut WriteBehindState<K, V>, key: K, value: V, delay_ms: u64) -> Effects<WriteBehindEffect<K, V>> {
    match state {
        WriteBehindState::Closed => {
            drop((key, value));
            Effects::one(WriteBehindEffect::RejectClosed)
        }
        WriteBehindState::Idle => {
            let attempt = seq.next();
            *state = WriteBehindState::Scheduled(Box::new(Scheduled {
                pending: IndexMap::from([(key, value)]),
                attempt,
                failures: 0,
            }));
            Effects::one(WriteBehindEffect::ArmTimer { attempt, delay_ms })
        }
        WriteBehindState::Scheduled(s) => {
            s.pending.insert(key, value);
            Effects::none()
        }
        WriteBehindState::Flushing(f) if f.goal == FlushGoal::Close => Effects::one(WriteBehindEffect::RejectClosed),
        WriteBehindState::Flushing(f) => {
            f.queued.insert(key, value);
            Effects::none()
        }
    }
}

fn apply_drop<K, V>(state: &mut WriteBehindState<K, V>, matches: Matcher<K, V>) -> Effects<WriteBehindEffect<K, V>> {
    match state {
        WriteBehindState::Scheduled(s) => {
            s.pending.retain(|k, v| !matches(k, v));
            if s.pending.is_empty() {
                *state = WriteBehindState::Idle;
                return Effects::one(WriteBehindEffect::CancelTimer);
            }
        }
        WriteBehindState::Flushing(f) => {
            f.in_flight.retain(|k, v| !matches(k, v));
            f.queued.retain(|k, v| !matches(k, v));
        }
        WriteBehindState::Idle | WriteBehindState::Closed => {}
    }
    Effects::none()
}

fn start_flush<K: Clone, V: Clone>(state: &mut WriteBehindState<K, V>, rows: IndexMap<K, V>, attempt: Attempt, failures: u32, goal: FlushGoal, cancel_timer: bool) -> Effects<WriteBehindEffect<K, V>> {
    let batch = rows.clone();
    *state = WriteBehindState::Flushing(Box::new(Flushing { in_flight: rows, queued: IndexMap::new(), attempt, failures, goal }));
    let write = WriteBehindEffect::WriteBatch { attempt, batch };
    if cancel_timer { Effects::two(WriteBehindEffect::CancelTimer, write) } else { Effects::one(write) }
}

/// New rows are refused: the buffer closed, or closes once its last write settles (`:202-204`).
pub fn is_closed<K, V>(state: &WriteBehindState<K, V>) -> bool {
    match state {
        WriteBehindState::Closed => true,
        WriteBehindState::Flushing(f) => f.goal == FlushGoal::Close,
        WriteBehindState::Idle | WriteBehindState::Scheduled(_) => false,
    }
}

/// Whether any row waits to be written or is being written.
pub fn has_pending<K, V>(state: &WriteBehindState<K, V>) -> bool {
    match state {
        WriteBehindState::Scheduled(s) => !s.pending.is_empty(),
        WriteBehindState::Flushing(f) => !f.in_flight.is_empty() || !f.queued.is_empty(),
        WriteBehindState::Idle | WriteBehindState::Closed => false,
    }
}

/// The latest queued or in-flight value for `key`, preserving read-your-own-writes while
/// coalesced writes wait for their timer or settle.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub fn peek<'a, K: Hash + Eq, V>(state: &'a WriteBehindState<K, V>, key: &K) -> Option<&'a V> {
    match state {
        WriteBehindState::Scheduled(s) => s.pending.get(key),
        WriteBehindState::Flushing(f) => f.queued.get(key).or_else(|| f.in_flight.get(key)),
        WriteBehindState::Idle | WriteBehindState::Closed => None,
    }
}

/// Visits every queued or in-flight `(key, value)` entry in `state` (latest value last).
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub fn visit_entries<K, V>(state: &WriteBehindState<K, V>, mut f: impl FnMut(&K, &V)) {
    match state {
        WriteBehindState::Scheduled(s) => {
            for (k, v) in &s.pending {
                f(k, v);
            }
        }
        WriteBehindState::Flushing(fl) => {
            for (k, v) in &fl.in_flight {
                f(k, v);
            }
            for (k, v) in &fl.queued {
                f(k, v);
            }
        }
        WriteBehindState::Idle | WriteBehindState::Closed => {}
    }
}

/// Visits every queued or in-flight value currently buffered in `state`.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub fn visit_values<K, V>(state: &WriteBehindState<K, V>, mut f: impl FnMut(&V)) {
    visit_entries(state, |_, v| f(v));
}
