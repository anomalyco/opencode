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

/// Whether an in-flight flush keeps the buffer open or closes it once settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlushGoal {
    KeepOpen,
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

pub fn step<K: Hash + Eq + Clone, V: Clone>(seq: &mut Seq, state: &mut WriteBehindState<K, V>, event: WriteBehindEvent<K, V>, delay_ms: u64) -> Effects<WriteBehindEffect<K, V>> {
    match std::mem::take(state) {
        WriteBehindState::Closed => {
            *state = WriteBehindState::Closed;
            match event {
                WriteBehindEvent::Set { .. } => Effects::one(WriteBehindEffect::RejectClosed),
                _ => Effects::none(),
            }
        }
        WriteBehindState::Idle => match event {
            WriteBehindEvent::CloseRequested => {
                *state = WriteBehindState::Closed;
                Effects::none()
            }
            WriteBehindEvent::Set { key, value } => {
                let attempt = seq.next();
                *state = WriteBehindState::Scheduled(Box::new(Scheduled {
                    pending: IndexMap::from([(key, value)]),
                    attempt,
                    failures: 0,
                }));
                Effects::one(WriteBehindEffect::ArmTimer { attempt, delay_ms })
            }
            _ => Effects::none(),
        },
        WriteBehindState::Scheduled(s) => scheduled(seq, state, s, event),
        WriteBehindState::Flushing(f) => flushing(seq, state, f, event, delay_ms),
    }
}

fn scheduled<K: Hash + Eq + Clone, V: Clone>(seq: &mut Seq, state: &mut WriteBehindState<K, V>, mut s: Box<Scheduled<K, V>>, event: WriteBehindEvent<K, V>) -> Effects<WriteBehindEffect<K, V>> {
    match event {
        WriteBehindEvent::Set { key, value } => {
            s.pending.insert(key, value);
            *state = WriteBehindState::Scheduled(s);
            Effects::none()
        }
        WriteBehindEvent::Drop(matches) => {
            s.pending.retain(|k, v| !matches(k, v));
            if s.pending.is_empty() {
                *state = WriteBehindState::Idle;
                return Effects::one(WriteBehindEffect::CancelTimer);
            }
            *state = WriteBehindState::Scheduled(s);
            Effects::none()
        }
        WriteBehindEvent::TimerFired { attempt: fired } if fired != s.attempt => {
            *state = WriteBehindState::Scheduled(s);
            Effects::none()
        }
        e @ (WriteBehindEvent::TimerFired { .. } | WriteBehindEvent::FlushRequested | WriteBehindEvent::CloseRequested) => {
            let Scheduled { pending, failures, .. } = *s;
            let attempt = seq.next();
            let batch = pending.clone();
            let goal = if matches!(e, WriteBehindEvent::CloseRequested) { FlushGoal::Close } else { FlushGoal::KeepOpen };
            *state = WriteBehindState::Flushing(Box::new(Flushing {
                in_flight: pending,
                queued: IndexMap::new(),
                attempt,
                failures,
                goal,
            }));
            Effects::two(WriteBehindEffect::CancelTimer, WriteBehindEffect::WriteBatch { attempt, batch })
        }
        _ => {
            *state = WriteBehindState::Scheduled(s);
            Effects::none()
        }
    }
}

fn flushing<K: Hash + Eq + Clone, V: Clone>(seq: &mut Seq, state: &mut WriteBehindState<K, V>, mut f: Box<Flushing<K, V>>, event: WriteBehindEvent<K, V>, delay_ms: u64) -> Effects<WriteBehindEffect<K, V>> {
    match event {
        WriteBehindEvent::Set { key, value } => {
            let eff = match f.goal {
                FlushGoal::Close => Effects::one(WriteBehindEffect::RejectClosed),
                FlushGoal::KeepOpen => {
                    f.queued.insert(key, value);
                    Effects::none()
                }
            };
            *state = WriteBehindState::Flushing(f);
            eff
        }
        WriteBehindEvent::Drop(matches) => {
            f.in_flight.retain(|k, v| !matches(k, v));
            f.queued.retain(|k, v| !matches(k, v));
            *state = WriteBehindState::Flushing(f);
            Effects::none()
        }
        WriteBehindEvent::CloseRequested => {
            f.goal = FlushGoal::Close;
            *state = WriteBehindState::Flushing(f);
            Effects::none()
        }
        WriteBehindEvent::WriteSucceeded { attempt } if attempt == f.attempt => match f.goal {
            FlushGoal::Close => {
                *state = WriteBehindState::Closed;
                Effects::none()
            }
            FlushGoal::KeepOpen if f.queued.is_empty() => {
                *state = WriteBehindState::Idle;
                Effects::none()
            }
            FlushGoal::KeepOpen => {
                let Flushing { queued, .. } = *f;
                let attempt = seq.next();
                *state = WriteBehindState::Scheduled(Box::new(Scheduled { pending: queued, attempt, failures: 0 }));
                Effects::one(WriteBehindEffect::ArmTimer { attempt, delay_ms })
            }
        },
        WriteBehindEvent::WriteFailed { attempt, error } if attempt == f.attempt => {
            let report = WriteBehindEffect::ReportError(error);
            // The database is closing with the app; there is no later write to retry with.
            if f.goal == FlushGoal::Close {
                *state = WriteBehindState::Closed;
                return Effects::one(report);
            }
            // The caller already saw these rows saved, so they are written again; rows set since then win.
            let Flushing { mut in_flight, queued, failures, .. } = *f;
            in_flight.extend(queued);
            if in_flight.is_empty() {
                *state = WriteBehindState::Idle;
                return Effects::one(report);
            }
            let attempt = seq.next();
            let backoff = delay_ms.saturating_mul(1 << failures.min(MAX_RETRY_EXPONENT));
            *state = WriteBehindState::Scheduled(Box::new(Scheduled {
                pending: in_flight,
                attempt,
                failures: failures + 1,
            }));
            // The retry is armed before the error is reported (`:174-180`).
            Effects::two(WriteBehindEffect::ArmTimer { attempt, delay_ms: backoff }, report)
        }
        _ => {
            *state = WriteBehindState::Flushing(f);
            Effects::none()
        }
    }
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
