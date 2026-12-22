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
/// How long a stop waits for an in-flight prompt to settle and be promoted before expiring.
pub const HOLD_SECS: f64 = 15.0;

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
    /// Latest live prompt dispatched while a session was idle, cleared once promoted or ended,
    /// so Esc in the `execution.started` → promotion window still holds without treating
    /// mid-run steers as unpromoted.
    unpromoted_idle: HashMap<String, String>,
    seq: Seq,
}

/// One session's stop.
#[derive(Clone, Debug, PartialEq)]
enum Stop {
    /// Asked at `at` (wall milliseconds, `App::now_ms`, the same in every window), until the
    /// server confirms within `CONFIRM_SECS`; `attempt` is its interrupt's.
    Asked { at: i64, attempt: Attempt, prompt: Option<String>, started: Option<i64> },
    /// Held at `at` (wall milliseconds) while `prompt` is still being accepted and promoted,
    /// until it settles or expires after `HOLD_SECS`.
    Holding { at: i64, prompt: Option<String>, started: Option<i64> },
    /// Retire on the next poll, even if no final step event ever arrives.
    Confirmed { prompt: Option<String> },
}

/// What happens to a session's stop.
pub enum Event {
    /// Stop pressed, at `now` (wall milliseconds).
    Pressed { now: i64, prompt: Option<String> },
    /// Stop pressed while `prompt` is still in flight; hold until settled or `HOLD_SECS` elapses.
    /// `started` is `Some` when `session.execution.started` already arrived before promotion.
    Hold { now: i64, prompt: Option<String>, started: Option<i64> },
    /// The held prompt settled and was promoted at `now`; send the interrupt and start `CONFIRM_SECS`.
    SendSettled { now: i64 },
    /// The held prompt was definitely rejected or never sent; drop the hold silently.
    SendFailed,
    /// The run ended, or the server said it was already idle.
    Confirmed,
    /// Its interrupt failed (`attempt`'s answer).
    Failed { attempt: Attempt },
    /// `now` is past its confirmation or hold window.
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
    /// The held prompt never settled within `HOLD_SECS`: clear the hold without inserting into
    /// `running`, since the server may never have received the prompt.
    HoldExpired,
}

fn is_due(at: i64, now: i64, limit: f64) -> bool {
    now.saturating_sub(at) as f64 / 1000.0 >= limit
}

fn remaining_secs(stop: &Stop, now_ms: i64) -> Option<f64> {
    let (at, limit) = match *stop {
        Stop::Asked { at, .. } => (at, CONFIRM_SECS),
        Stop::Holding { at, .. } => (at, HOLD_SECS),
        Stop::Confirmed { .. } => return None,
    };
    Some((at.saturating_sub(now_ms) as f64 / 1000.0 + limit).max(0.0))
}

/// One session's stop machine: `None` is not stopping.
fn step(stop: &mut Option<Stop>, seq: &mut Seq, event: Event) -> Effects<Effect> {
    match (stop.take(), event) {
        (None | Some(Stop::Confirmed { .. }), Event::Pressed { now, prompt }) => {
            let attempt = seq.next();
            *stop = Some(Stop::Asked { at: now, attempt, prompt, started: None });
            Effects::one(Effect::Interrupt(attempt))
        }
        (None | Some(Stop::Confirmed { .. }), Event::Hold { now, prompt, started }) => {
            *stop = Some(Stop::Holding { at: now, prompt, started });
            Effects::none()
        }
        (Some(Stop::Holding { prompt, started, .. }), Event::SendSettled { now }) => {
            let attempt = seq.next();
            *stop = Some(Stop::Asked { at: now, attempt, prompt, started });
            Effects::one(Effect::Interrupt(attempt))
        }
        (Some(Stop::Holding { .. }), Event::SendFailed) => Effects::none(),
        (Some(Stop::Asked { at, attempt, prompt, .. }), Event::Started(started)) => {
            *stop = Some(Stop::Asked { at, attempt, prompt, started: Some(started) });
            Effects::none()
        }
        (Some(Stop::Holding { at, prompt, .. }), Event::Started(started)) => {
            *stop = Some(Stop::Holding { at, prompt, started: Some(started) });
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
        (Some(Stop::Asked { at, .. }), Event::Due { now }) if is_due(at, now, CONFIRM_SECS) => {
            *stop = None;
            Effects::one(Effect::Resume { failed: false })
        }
        (Some(Stop::Holding { at, .. }), Event::Due { now }) if is_due(at, now, HOLD_SECS) => {
            *stop = None;
            Effects::one(Effect::HoldExpired)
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
                Stop::Asked { prompt, .. } | Stop::Holding { prompt, .. } | Stop::Confirmed { prompt } => prompt.as_ref(),
            };
            if let Some(p) = prompt {
                total = total.saturating_add(p.capacity());
            }
        }
        total = total.saturating_add(
            self.unpromoted_idle.capacity().saturating_mul(size_of::<String>() * 2 + 1),
        );
        for (sid, pid) in &self.unpromoted_idle {
            total = total.saturating_add(sid.capacity()).saturating_add(pid.capacity());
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
        matches!(self.by.get(sid), Some(Stop::Asked { .. } | Stop::Holding { .. }))
    }

    /// Whether `sid` currently holds a stop waiting on an in-flight prompt.
    pub fn is_holding(&self, sid: &str) -> bool {
        matches!(self.by.get(sid), Some(Stop::Holding { .. }))
    }

    /// Whether `sid` holds a stop whose execution start has already been observed.
    pub fn has_started_hold(&self, sid: &str) -> bool {
        matches!(self.by.get(sid), Some(Stop::Holding { started: Some(_), .. }))
    }

    /// Returns the prompt ID of `sid`'s held stop, if any.
    pub fn held_prompt(&self, sid: &str) -> Option<&str> {
        match self.by.get(sid) {
            Some(Stop::Holding { prompt, .. }) => prompt.as_deref(),
            _ => None,
        }
    }

    /// Whether `sid` is holding a stop for the exact `prompt` ID.
    pub fn holding(&self, sid: &str, prompt: &str) -> bool {
        self.held_prompt(sid) == Some(prompt)
    }

    /// Records the latest live prompt dispatched while `sid` was idle, until it is promoted.
    pub fn record_idle_send(&mut self, sid: &str, prompt_id: &str) {
        self.unpromoted_idle.insert(sid.to_owned(), prompt_id.to_owned());
    }

    /// Returns the unpromoted idle prompt ID tracked for `sid`, if any.
    pub fn idle_send(&self, sid: &str) -> Option<&str> {
        self.unpromoted_idle.get(sid).map(String::as_str)
    }

    /// Whether `sid` tracks an unpromoted idle prompt matching `prompt_id` (or any when `None`).
    pub fn has_idle_send(&self, sid: &str, prompt_id: Option<&str>) -> bool {
        self.unpromoted_idle
            .get(sid)
            .is_some_and(|held| prompt_id.is_none_or(|id| held.as_str() == id))
    }

    /// Clears the unpromoted idle prompt tracked for `sid` when it matches `prompt_id`
    /// (or unconditionally when `None`).
    pub fn clear_idle_send(&mut self, sid: &str, prompt_id: Option<&str>) {
        if self.has_idle_send(sid, prompt_id) {
            self.unpromoted_idle.remove(sid);
        }
    }

    /// Whether any tracked unpromoted idle prompt satisfies `pred(session_id, prompt_id)`.
    pub fn any_idle_send(&self, mut pred: impl FnMut(&str, &str) -> bool) -> bool {
        self.unpromoted_idle.iter().any(|(sid, pid)| pred(sid.as_str(), pid.as_str()))
    }

    /// Retains only unpromoted idle prompts matching `keep(session_id, prompt_id)`.
    pub fn retain_idle_send(&mut self, mut keep: impl FnMut(&str, &str) -> bool) {
        self.unpromoted_idle.retain(|sid, pid| keep(sid.as_str(), pid.as_str()));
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
        let drop_idle = matches!(
            (&event, self.by.get(sid)),
            (Event::Due { now }, Some(Stop::Holding { at, started: Some(_), .. })) if is_due(*at, *now, HOLD_SECS)
        );
        let mut stop = self.by.remove(sid);
        let effects = step(&mut stop, &mut self.seq, event);
        if let Some(stop) = stop { self.by.insert(sid.to_owned(), stop); }
        if drop_idle {
            self.unpromoted_idle.remove(sid);
        }
        effects
    }

    pub fn defer_start(&mut self, sid: &str, at: i64) {
        self.step(sid, Event::Started(at));
    }

    /// Neither the original echo nor its delivery proves a successor. If the
    /// start preceded delivery, use the server's start time for Working's age.
    /// While holding for an in-flight prompt, no delivery cancels the hold.
    pub fn resumed(&mut self, sid: &str, message: Option<&str>, now: i64) -> Option<i64> {
        let (prompt, started) = match self.by.get(sid)? {
            Stop::Asked { prompt, started, .. } => (prompt, *started),
            Stop::Holding { .. } => return None,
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

    /// Seconds left until this server's earliest unconfirmed or held Stop.
    pub fn next_timeout(&self, now_ms: i64) -> Option<f64> {
        self.by.values().filter_map(|stop| remaining_secs(stop, now_ms)).reduce(f64::min)
    }

    /// Parked servers retire confirmations and honor the same deadlines as poll.
    pub fn readiness(&self, now_ms: i64, now_inst: Instant) -> Readiness {
        if self.by.is_empty() {
            return Readiness::Idle;
        }
        let mut earliest: Option<f64> = None;
        for stop in self.by.values() {
            match *stop {
                Stop::Asked { at, .. } if is_due(at, now_ms, CONFIRM_SECS) => return Readiness::ReadyNow,
                Stop::Holding { at, .. } if is_due(at, now_ms, HOLD_SECS) => return Readiness::ReadyNow,
                Stop::Confirmed { .. } => return Readiness::ReadyNow,
                Stop::Asked { .. } | Stop::Holding { .. } => {
                    if let Some(left) = remaining_secs(stop, now_ms) {
                        earliest = Some(earliest.map_or(left, |e| e.min(left)));
                    }
                }
            }
        }
        earliest.map_or(Readiness::Idle, |left| Readiness::DueAt(now_inst + Duration::from_secs_f64(left)))
    }

    /// Splits tracked stops into sessions whose confirmation or hold window expired at `now_ms`
    /// and sessions already confirmed and ready to retire.
    pub fn due_and_closing(&self, now_ms: i64) -> (Vec<String>, Vec<String>) {
        let mut due = Vec::new();
        let mut closing = Vec::new();
        for (sid, stop) in &self.by {
            match *stop {
                Stop::Asked { at, .. } if is_due(at, now_ms, CONFIRM_SECS) => due.push(sid.clone()),
                Stop::Holding { at, .. } if is_due(at, now_ms, HOLD_SECS) => due.push(sid.clone()),
                Stop::Confirmed { .. } => closing.push(sid.clone()),
                Stop::Asked { .. } | Stop::Holding { .. } => {}
            }
        }
        (due, closing)
    }

    /// A fresh active list also confirms sessions that ended while the event stream was away.
    /// Held stops stay intact because their in-flight prompt has not landed in `active` yet.
    pub fn reconcile(&mut self, active: &[String]) {
        let ended: Vec<String> = self
            .by
            .iter()
            .filter(|&(id, stop)| !matches!(stop, Stop::Holding { .. }) && !active.contains(id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in ended {
            self.step(&id, Event::Confirmed);
        }
    }
}
