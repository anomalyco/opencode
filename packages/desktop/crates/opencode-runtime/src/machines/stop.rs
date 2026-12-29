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
/// How often a stop held for an in-flight prompt checks that the prompt can still be promoted:
/// it keeps waiting while it can, and expires once it can't.
pub const HOLD_SECS: f64 = 15.0;
/// How long an accepted unpromoted idle send stays tracked after a predecessor execution fails
/// without a successor starting, preserving successor stop-hold without sticking busy forever.
pub const POST_FAIL_GRACE_SECS: f64 = 5.0;

/// Non-swapping tri-state readiness for parked-server stop deadlines and confirmations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readiness {
    Idle,
    ReadyNow,
    DueAt(Instant),
}

/// Action returned by [`StopMachine::held_reconcile_plan`] for a held stop after an authoritative
/// (pre-filter) active-session snapshot.
pub enum HeldReconcile {
    Settle { sid: String, prompt: String, running: bool },
    SetServerRunning { sid: String, running: bool },
    RefreshActive,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct IdleSend {
    prompt: String,
    /// Earliest `Request::Active` dispatch epoch allowed to clear this entry once accepted.
    min_active_epoch: u64,
    /// Whether `min_active_epoch` was already refreshed on the first transition to `Accepted`.
    accepted: bool,
    /// Wall-ms timestamp (`App::now_ms`) when a post-failure grace window started, if armed.
    failed_at: Option<i64>,
}

/// Per-server collection of sessions currently being stopped, shared across windows via peer state.
#[derive(Default)]
pub struct StopMachine {
    /// Sessions stopped, through the frame in which the server confirms.
    by: HashMap<String, Stop>,
    /// Latest live prompt dispatched while a session was idle, cleared once promoted or ended,
    /// so Esc in the `execution.started` → promotion window still holds without treating
    /// mid-run steers as unpromoted.
    unpromoted_idle: HashMap<String, IdleSend>,
    /// Latest completed `Incoming::Active` snapshot epoch (wrap-safe max) for this server.
    last_active_epoch: Option<u64>,
    seq: Seq,
}

/// One session's stop.
#[derive(Clone, Debug, PartialEq)]
enum Stop {
    /// Asked at `at` (wall milliseconds, `App::now_ms`, the same in every window), until the
    /// server confirms within `CONFIRM_SECS`; `attempt` is its interrupt's.
    Asked { at: i64, attempt: Attempt, prompt: Option<String>, started: Option<i64> },
    /// Held at `at` (wall milliseconds) while `prompt` is still being accepted and promoted,
    /// until it settles, or a check every `HOLD_SECS` finds it's no longer in flight.
    Holding {
        at: i64,
        prompt: Option<String>,
        started: Option<i64>,
        /// Pre-suppression server execution state (SSE + pre-filter `Incoming::Active`).
        server_running: bool,
        /// Set when a server transcript page proved `prompt` landed while `active_sync` was unsynced.
        page_promoted: bool,
        /// Earliest `Request::Active` dispatch epoch allowed to clear `server_running` or discard a page-proven hold.
        min_active_epoch: u64,
        /// Whether `min_active_epoch` was already refreshed on the first transition to `Accepted`.
        accepted: bool,
    },
    /// Retire on the next poll, even if no final step event ever arrives.
    Confirmed { prompt: Option<String> },
}

/// What happens to a session's stop.
pub enum Event {
    /// Stop pressed, at `now` (wall milliseconds).
    Pressed { now: i64, prompt: Option<String> },
    /// Stop pressed while `prompt` is still in flight; hold until it settles or is no longer in flight.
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
    /// `now` is past its confirmation or hold window. `in_flight`: the held prompt can still be
    /// promoted, so its hold waits another `HOLD_SECS`.
    Due { now: i64, in_flight: bool },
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
    /// The held prompt never settled and is no longer in flight: clear the hold without inserting into
    /// `running`, since the server may never have received the prompt.
    HoldExpired,
}

/// Whether a wrapping monotonic `ActiveSync` epoch `snapshot` is at or after `min`.
pub fn epoch_reaches(snapshot: u64, min: u64) -> bool {
    snapshot.wrapping_sub(min) < (1u64 << 63)
}

fn epoch_max(a: u64, b: u64) -> u64 {
    if epoch_reaches(a, b) { a } else { b }
}

fn is_due(at: i64, now: i64, limit: f64) -> bool {
    now.saturating_sub(at) as f64 / 1000.0 >= limit
}

fn remaining_limit(at: i64, now_ms: i64, limit: f64) -> f64 {
    (at.saturating_sub(now_ms) as f64 / 1000.0 + limit).max(0.0)
}

fn remaining_secs(stop: &Stop, now_ms: i64) -> Option<f64> {
    let (at, limit) = match *stop {
        Stop::Asked { at, .. } => (at, CONFIRM_SECS),
        Stop::Holding { at, .. } => (at, HOLD_SECS),
        Stop::Confirmed { .. } => return None,
    };
    Some(remaining_limit(at, now_ms, limit))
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
            *stop = Some(Stop::Holding {
                at: now,
                prompt,
                started,
                server_running: started.is_some(),
                page_promoted: false,
                min_active_epoch: 0,
                accepted: false,
            });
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
        (Some(Stop::Holding { at, prompt, page_promoted, min_active_epoch, accepted, .. }), Event::Started(started)) => {
            *stop = Some(Stop::Holding {
                at,
                prompt,
                started: Some(started),
                server_running: true,
                page_promoted,
                min_active_epoch,
                accepted,
            });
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
        (Some(Stop::Asked { at, .. }), Event::Due { now, .. }) if is_due(at, now, CONFIRM_SECS) => {
            *stop = None;
            Effects::one(Effect::Resume { failed: false })
        }
        (Some(mut held @ Stop::Holding { .. }), Event::Due { now, in_flight: true }) => {
            if let Stop::Holding { at, .. } = &mut held
                && is_due(*at, now, HOLD_SECS)
            {
                *at = now;
            }
            *stop = Some(held);
            Effects::none()
        }
        (Some(Stop::Holding { at, .. }), Event::Due { now, in_flight: false }) if is_due(at, now, HOLD_SECS) => {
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
            self.unpromoted_idle.capacity().saturating_mul(size_of::<String>() + size_of::<IdleSend>() + 1),
        );
        for (sid, entry) in &self.unpromoted_idle {
            total = total.saturating_add(sid.capacity()).saturating_add(entry.prompt.capacity());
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

    /// Pre-suppression server execution state recorded on `sid`'s held stop, if any.
    pub fn held_server_running(&self, sid: &str) -> bool {
        matches!(self.by.get(sid), Some(Stop::Holding { server_running: true, .. }))
    }

    /// Updates the pre-suppression server execution flag on `sid`'s held stop.
    pub fn set_held_server_running(&mut self, sid: &str, running: bool) {
        if let Some(Stop::Holding { server_running, .. }) = self.by.get_mut(sid) {
            *server_running = running;
        }
    }

    /// Marks `sid`'s held stop for `prompt` as already proved promoted by a server transcript page
    /// while `active_sync` was unsynced. Returns `true` if the flag changed.
    pub fn mark_held_page_promoted(&mut self, sid: &str, prompt: &str) -> bool {
        let Some(Stop::Holding { prompt: Some(held), page_promoted, .. }) = self.by.get_mut(sid) else {
            return false;
        };
        if held.as_str() != prompt || *page_promoted {
            return false;
        }
        *page_promoted = true;
        true
    }

    /// Returns the held prompt ID for `sid` when it was already proved promoted by a page while unsynced.
    pub fn promoted_held_prompt(&self, sid: &str) -> Option<&str> {
        match self.by.get(sid) {
            Some(Stop::Holding { prompt: Some(p), page_promoted: true, .. }) => Some(p.as_str()),
            _ => None,
        }
    }

    /// Initializes a held stop's `min_active_epoch` and `accepted` flags from the matching
    /// `unpromoted_idle` entry when present, or from the caller's defaults otherwise.
    pub fn init_held_epoch(
        &mut self,
        sid: &str,
        prompt: &str,
        default_min_epoch: u64,
        default_accepted: bool,
    ) {
        let (min_epoch, is_accepted) = match self.unpromoted_idle.get(sid) {
            Some(entry) if entry.prompt.as_str() == prompt => {
                if !entry.accepted && default_accepted {
                    (epoch_max(entry.min_active_epoch, default_min_epoch), true)
                } else {
                    (entry.min_active_epoch, entry.accepted)
                }
            }
            _ => (default_min_epoch, default_accepted),
        };
        if let Some(Stop::Holding { prompt: Some(held), min_active_epoch, accepted, .. }) = self.by.get_mut(sid)
            && held.as_str() == prompt
        {
            *min_active_epoch = min_epoch;
            *accepted = is_accepted;
        }
    }

    /// Records the latest completed `Incoming::Active` snapshot epoch (wrap-safe max).
    pub fn note_active_snapshot(&mut self, epoch: u64) {
        self.last_active_epoch = Some(match self.last_active_epoch {
            Some(prev) => epoch_max(prev, epoch),
            None => epoch,
        });
    }

    /// Whether the latest completed `Incoming::Active` snapshot reached `sid`'s held stop's
    /// `min_active_epoch`.
    pub fn held_epoch_reached(&self, sid: &str) -> bool {
        let Some(Stop::Holding { min_active_epoch, .. }) = self.by.get(sid) else {
            return false;
        };
        self.last_active_epoch.is_some_and(|synced| epoch_reaches(synced, *min_active_epoch))
    }

    /// Computes reconciliation actions for held stops given `snapshot_epoch` and an authoritative
    /// (pre-filter) active predicate. Idle snapshots predating a hold's `min_active_epoch` are skipped.
    pub fn held_reconcile_plan(
        &self,
        snapshot_epoch: u64,
        mut is_active: impl FnMut(&str) -> bool,
    ) -> Vec<HeldReconcile> {
        let mut out = Vec::new();
        let mut need_refresh = false;
        for (sid, stop) in &self.by {
            let Stop::Holding { prompt, server_running, page_promoted, min_active_epoch, .. } = stop else { continue };
            let running = is_active(sid.as_str());
            if !running && !epoch_reaches(snapshot_epoch, *min_active_epoch) {
                need_refresh |= *page_promoted;
                continue;
            }
            if *page_promoted && let Some(pid) = prompt.as_ref() {
                out.push(HeldReconcile::Settle { sid: sid.clone(), prompt: pid.clone(), running });
            } else if running != *server_running {
                out.push(HeldReconcile::SetServerRunning { sid: sid.clone(), running });
            }
        }
        if need_refresh {
            out.push(HeldReconcile::RefreshActive);
        }
        out
    }

    /// Records the latest live prompt dispatched while `sid` was idle, until it is promoted.
    pub fn record_idle_send(&mut self, sid: &str, prompt_id: &str, min_active_epoch: u64) {
        self.unpromoted_idle.insert(
            sid.to_owned(),
            IdleSend { prompt: prompt_id.to_owned(), min_active_epoch, accepted: false, failed_at: None },
        );
    }

    /// Whether `sid` tracks `prompt_id` (in `unpromoted_idle` or a held stop) and has not yet
    /// refreshed `min_active_epoch` on acceptance.
    pub fn needs_idle_send_accepted(&self, sid: &str, prompt_id: &str) -> bool {
        self.unpromoted_idle
            .get(sid)
            .is_some_and(|e| e.prompt.as_str() == prompt_id && !e.accepted)
            || matches!(
                self.by.get(sid),
                Some(Stop::Holding { prompt: Some(p), accepted: false, .. }) if p.as_str() == prompt_id
            )
    }

    /// Refreshes `min_active_epoch` once on the first transition of `prompt_id` to `Accepted`
    /// for both `unpromoted_idle` and any matching held stop.
    pub fn mark_idle_send_accepted(&mut self, sid: &str, prompt_id: &str, min_active_epoch: u64) {
        if let Some(entry) = self.unpromoted_idle.get_mut(sid)
            && entry.prompt.as_str() == prompt_id
            && !entry.accepted
        {
            entry.accepted = true;
            entry.min_active_epoch = epoch_max(entry.min_active_epoch, min_active_epoch);
        }
        if let Some(Stop::Holding { prompt: Some(held), min_active_epoch: held_min, accepted, .. }) = self.by.get_mut(sid)
            && held.as_str() == prompt_id
            && !*accepted
        {
            *accepted = true;
            *held_min = epoch_max(*held_min, min_active_epoch);
        }
    }

    /// Starts the bounded post-failure grace window for `sid`'s unpromoted idle send (without
    /// extending an already-armed window on repeated failures).
    pub fn arm_idle_send_expiry(&mut self, sid: &str, now_ms: i64) {
        if let Some(entry) = self.unpromoted_idle.get_mut(sid) {
            entry.failed_at.get_or_insert(now_ms);
        }
    }

    /// Cancels any armed post-failure grace window once a successor execution starts for `sid`.
    pub fn clear_idle_send_expiry(&mut self, sid: &str) {
        if let Some(entry) = self.unpromoted_idle.get_mut(sid) {
            entry.failed_at = None;
        }
    }

    /// Whether any unpromoted idle send currently has an armed post-failure grace window.
    pub fn has_expiring_idle_send(&self) -> bool {
        self.unpromoted_idle.values().any(|e| e.failed_at.is_some())
    }

    /// Returns the unpromoted idle prompt ID tracked for `sid`, if any.
    pub fn idle_send(&self, sid: &str) -> Option<&str> {
        self.unpromoted_idle.get(sid).map(|e| e.prompt.as_str())
    }

    /// Whether `sid` tracks an unpromoted idle prompt matching `prompt_id` (or any when `None`).
    pub fn has_idle_send(&self, sid: &str, prompt_id: Option<&str>) -> bool {
        self.unpromoted_idle
            .get(sid)
            .is_some_and(|held| prompt_id.is_none_or(|id| held.prompt.as_str() == id))
    }

    /// Clears the unpromoted idle prompt tracked for `sid` when it matches `prompt_id`
    /// (or unconditionally when `None`).
    pub fn clear_idle_send(&mut self, sid: &str, prompt_id: Option<&str>) {
        if self.has_idle_send(sid, prompt_id) {
            self.unpromoted_idle.remove(sid);
        }
    }

    /// Whether any tracked unpromoted idle prompt satisfies `pred(session_id, prompt_id, min_active_epoch, grace_armed)`.
    pub fn any_idle_send(&self, mut pred: impl FnMut(&str, &str, u64, bool) -> bool) -> bool {
        self.unpromoted_idle
            .iter()
            .any(|(sid, e)| pred(sid.as_str(), e.prompt.as_str(), e.min_active_epoch, e.failed_at.is_some()))
    }

    /// Retains only unpromoted idle prompts matching `keep(session_id, prompt_id, min_active_epoch, grace_armed)`.
    pub fn retain_idle_send(&mut self, mut keep: impl FnMut(&str, &str, u64, bool) -> bool) {
        self.unpromoted_idle
            .retain(|sid, e| keep(sid.as_str(), e.prompt.as_str(), e.min_active_epoch, e.failed_at.is_some()));
    }

    /// Sessions whose unpromoted idle send post-failure grace window elapsed at `now_ms`.
    pub fn due_idle_sends(&self, now_ms: i64) -> Vec<String> {
        self.unpromoted_idle
            .iter()
            .filter_map(|(sid, e)| {
                e.failed_at
                    .filter(|&at| is_due(at, now_ms, POST_FAIL_GRACE_SECS))
                    .map(|_| sid.clone())
            })
            .collect()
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
            (Event::Due { now, in_flight: false }, Some(Stop::Holding { at, started: Some(_), .. })) if is_due(*at, *now, HOLD_SECS)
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
        self.clear_idle_send_expiry(sid);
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

    /// Seconds left until this server's earliest unconfirmed stop, held stop, or post-failure idle-send expiry.
    pub fn next_timeout(&self, now_ms: i64) -> Option<f64> {
        let stop_min = self.by.values().filter_map(|stop| remaining_secs(stop, now_ms)).reduce(f64::min);
        let idle_min = self
            .unpromoted_idle
            .values()
            .filter_map(|e| e.failed_at.map(|at| remaining_limit(at, now_ms, POST_FAIL_GRACE_SECS)))
            .reduce(f64::min);
        match (stop_min, idle_min) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Parked servers retire confirmations and honor the same deadlines as poll.
    pub fn readiness(&self, now_ms: i64, now_inst: Instant) -> Readiness {
        if self.by.is_empty() && !self.has_expiring_idle_send() {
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
        for entry in self.unpromoted_idle.values() {
            let Some(at) = entry.failed_at else { continue };
            if is_due(at, now_ms, POST_FAIL_GRACE_SECS) {
                return Readiness::ReadyNow;
            }
            let left = remaining_limit(at, now_ms, POST_FAIL_GRACE_SECS);
            earliest = Some(earliest.map_or(left, |e| e.min(left)));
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
