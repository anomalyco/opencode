//! Pure optimistic stop state machine for interrupting running sessions.
//!
//! Stop lands on the press, then the server is asked to interrupt the session with `resume`,
//! matching Desktop's composer (`session/composer/adapter.ts:56-60`; `composer/machine.ts`
//! `stop` → `interrupt`). Its execution end, already-idle reply, or idle snapshot confirms the
//! stop. An interrupt that fails, or that the server hasn't confirmed within [`CONFIRM_SECS`],
//! puts the run back. Each stop carries an [`Attempt`] so the answer to an earlier stop never
//! touches a later one.

use std::collections::HashMap;
use std::time::Duration;

use rune::machine::{Attempt, Effects, Seq};
use rune::time::Instant;

/// How long the server has to confirm a stop before the run shows again.
pub const CONFIRM_SECS: f64 = 5.0;

/// Non-swapping tri-state readiness for parked-server stop deadlines and confirmations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readiness {
    Idle,
    ReadyNow,
    DueAt(Instant),
}

/// Per-server collection of sessions currently being stopped, shared across windows via peer state.
#[derive(Default)]
pub struct StopMachine {
    /// Sessions stopped, through the frame in which the server confirms.
    by: HashMap<String, Stop>,
    seq: Seq,
}

/// One session's stop.
#[derive(Clone, Debug, PartialEq)]
enum Stop {
    /// Asked at `at` (wall milliseconds, `App::now_ms`, the same in every window), until the
    /// server confirms within `CONFIRM_SECS`; `attempt` is its interrupt's.
    Asked { at: i64, attempt: Attempt, prompt: Option<String>, started: Option<i64> },
    /// Retire on the next poll, even if no final step event ever arrives.
    Confirmed { prompt: Option<String> },
}

/// What happens to a session's stop.
pub enum Event {
    /// Stop pressed, at `now` (wall milliseconds).
    Pressed { now: i64, prompt: Option<String> },
    /// The run ended, or the server said it was already idle.
    Confirmed,
    /// Its interrupt failed (`attempt`'s answer).
    Failed { attempt: Attempt },
    /// `now` is past its confirmation window.
    Due { now: i64 },
    /// A start raced the interrupt; keep its timestamp until a delivery proves ownership.
    Started(i64),
    /// A successor was identified.
    Resumed,
    /// A prompt went to the session, or a send failed before asking.
    Forgotten,
    /// The frame that confirmed the stop has finished.
    Closed,
}

#[derive(Debug, PartialEq)]
pub enum Effect {
    /// Send the interrupt under this attempt.
    Interrupt(Attempt),
    /// The stop is undone: the run shows again; `failed` says the interrupt failed rather than
    /// went unconfirmed.
    Resume { failed: bool },
}

fn is_due(at: i64, now: i64) -> bool {
    (now - at) as f64 / 1000.0 >= CONFIRM_SECS
}

/// One session's stop machine: `None` is not stopping.
fn step(stop: &mut Option<Stop>, seq: &mut Seq, event: Event) -> Effects<Effect> {
    match (stop.take(), event) {
        (None | Some(Stop::Confirmed { .. }), Event::Pressed { now, prompt }) => {
            let attempt = seq.next();
            *stop = Some(Stop::Asked { at: now, attempt, prompt, started: None });
            Effects::one(Effect::Interrupt(attempt))
        }
        (Some(Stop::Asked { at, attempt, prompt, .. }), Event::Started(started)) => {
            *stop = Some(Stop::Asked { at, attempt, prompt, started: Some(started) });
            Effects::none()
        }
        (Some(Stop::Asked { prompt, .. }), Event::Confirmed) => {
            *stop = Some(Stop::Confirmed { prompt });
            Effects::none()
        }
        (Some(Stop::Asked { attempt, .. }), Event::Failed { attempt: a }) if attempt == a => {
            *stop = None;
            Effects::one(Effect::Resume { failed: true })
        }
        (Some(Stop::Asked { at, .. }), Event::Due { now }) if is_due(at, now) => {
            *stop = None;
            Effects::one(Effect::Resume { failed: false })
        }
        (Some(_), Event::Forgotten | Event::Resumed)
        | (Some(Stop::Confirmed { .. }), Event::Closed) => Effects::none(),
        (previous, _) => {
            *stop = previous;
            Effects::none()
        }
    }
}

impl StopMachine {
    /// Approximate heap bytes owned by pending/confirmed stop entries.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = self.by.capacity().saturating_mul(size_of::<String>() + size_of::<Stop>() + 1);
        for (sid, stop) in &self.by {
            total = total.saturating_add(sid.capacity());
            let prompt = match stop {
                Stop::Asked { prompt, .. } | Stop::Confirmed { prompt } => prompt.as_ref(),
            };
            if let Some(p) = prompt {
                total = total.saturating_add(p.capacity());
            }
        }
        total
    }

    /// Whether no session currently has a pending or confirmed stop.
    pub fn is_empty(&self) -> bool {
        self.by.is_empty()
    }

    /// Stopped, and its last step may still be open: it doesn't count as busy.
    pub fn has(&self, sid: &str) -> bool {
        self.by.contains_key(sid)
    }

    /// Stopped and not confirmed yet: a resync mustn't bring it back.
    pub fn pending(&self, sid: &str) -> bool {
        matches!(self.by.get(sid), Some(Stop::Asked { .. }))
    }

    /// Confirmed this frame; a new execution may start immediately.
    pub fn confirmed(&self, sid: &str) -> bool {
        matches!(self.by.get(sid), Some(Stop::Confirmed { .. }))
    }

    /// Whether `sid` is awaiting confirmation for the exact `attempt`.
    pub fn is_asked_attempt(&self, sid: &str, attempt: Attempt) -> bool {
        matches!(self.by.get(sid), Some(Stop::Asked { attempt: a, .. }) if *a == attempt)
    }

    pub fn step(&mut self, sid: &str, event: Event) -> Effects<Effect> {
        let mut stop = self.by.remove(sid);
        let effects = step(&mut stop, &mut self.seq, event);
        if let Some(stop) = stop { self.by.insert(sid.to_owned(), stop); }
        effects
    }

    pub fn defer_start(&mut self, sid: &str, at: i64) {
        self.step(sid, Event::Started(at));
    }

    /// Neither the original echo nor its delivery proves a successor. If the
    /// start preceded delivery, use the server's start time for Working's age.
    pub fn resumed(&mut self, sid: &str, message: Option<&str>, now: i64) -> Option<i64> {
        let (prompt, started) = match self.by.get(sid)? {
            Stop::Asked { prompt, started, .. } => (prompt, *started),
            Stop::Confirmed { prompt } => (prompt, None),
        };
        if message.is_some() && message == prompt.as_deref() {
            return None;
        }
        self.step(sid, Event::Resumed);
        Some(started.unwrap_or(now))
    }

    /// Retires a confirmed stop entry for `sid`, returning `true` when it was removed.
    pub fn close(&mut self, sid: &str) -> bool {
        let had = self.confirmed(sid);
        self.step(sid, Event::Closed);
        had && !self.by.contains_key(sid)
    }

    /// A prompt went to `sid`: it's no longer being stopped.
    pub fn forget(&mut self, sid: &str) {
        self.step(sid, Event::Forgotten);
    }

    /// Seconds left until this server's earliest unconfirmed Stop.
    pub fn next_timeout(&self, now_ms: i64) -> Option<f64> {
        self.by.values().filter_map(|stop| match *stop {
            Stop::Asked { at, .. } => Some(at),
            Stop::Confirmed { .. } => None,
        }).min().map(|at| ((at - now_ms) as f64 / 1000.0 + CONFIRM_SECS).max(0.0))
    }

    /// Parked servers retire confirmations and honor the same deadlines as poll.
    pub fn readiness(&self, now_ms: i64, now_inst: Instant) -> Readiness {
        if self.by.is_empty() {
            return Readiness::Idle;
        }
        let mut earliest: Option<i64> = None;
        for stop in self.by.values() {
            match *stop {
                Stop::Asked { at, .. } if is_due(at, now_ms) => return Readiness::ReadyNow,
                Stop::Asked { at, .. } => earliest = Some(earliest.map_or(at, |e| e.min(at))),
                Stop::Confirmed { .. } => return Readiness::ReadyNow,
            }
        }
        earliest.map_or(Readiness::Idle, |at| {
            let left = ((at - now_ms) as f64 / 1000.0 + CONFIRM_SECS).max(0.0);
            Readiness::DueAt(now_inst + Duration::from_secs_f64(left))
        })
    }

    /// Splits tracked stops into sessions whose confirmation window expired at `now_ms` and
    /// sessions already confirmed and ready to retire.
    pub fn due_and_closing(&self, now_ms: i64) -> (Vec<String>, Vec<String>) {
        let mut due = Vec::new();
        let mut closing = Vec::new();
        for (sid, stop) in &self.by {
            match *stop {
                Stop::Asked { at, .. } if is_due(at, now_ms) => due.push(sid.clone()),
                Stop::Confirmed { .. } => closing.push(sid.clone()),
                Stop::Asked { .. } => {}
            }
        }
        (due, closing)
    }

    /// A fresh active list also confirms sessions that ended while the event stream was away.
    pub fn reconcile(&mut self, active: &[String]) {
        let ended: Vec<String> = self.by.keys().filter(|id| !active.contains(id)).cloned().collect();
        for id in ended {
            self.step(&id, Event::Confirmed);
        }
    }
}
