//! Stop lands on the press. In the same frame the open session leaves `running`
//! and its unfinished steps stop counting as busy, so Stop turns back into Send, Working goes
//! and the composer takes the next prompt; then the server is asked to interrupt it, with
//! `resume`, as Desktop's composer asks (`session/composer/adapter.ts:56-60`; `composer/machine.ts`
//! `stop` → `interrupt`), so steers already waiting run next. Its execution end, already-idle
//! reply or idle snapshot confirms the stop. An interrupt that fails, or that the server hasn't
//! confirmed within [`CONFIRM_SECS`], puts the run back and says so. Each stop has its attempt,
//! which its interrupt's answer carries back (`Ticket`), so the answer to an earlier stop never
//! touches a later one.

use std::collections::HashMap;

use opencode_kit::client::{Ticket, TicketKind, Write};
use opencode_kit::model::Message;
use rune::machine::{Attempt, Effects, Seq};
use serde_json::json;

use crate::{App, Route, Source};

/// How long the server has to confirm a stop before the run shows again.
pub const CONFIRM_SECS: f64 = 5.0;
/// How long the fixture's server takes to confirm one.
pub const FIXTURE_SECS: f64 = 1.2;
/// How much of the fixture's stream was already on its way when the stop went out.
const ON_THE_WAY_SECS: f64 = 0.3;

/// The sessions being stopped, in the server's copy (`windows::peer`): a stop one window
/// pressed holds in all of them.
#[derive(Default)]
pub struct Stops {
    /// Sessions stopped, until the server confirms and their last step closes.
    by: HashMap<String, Stop>,
    seq: Seq,
    /// `/api/session/active` sync & retry state shared across the server's windows
    /// (`reconnect::ActiveSync`). Stored here rather than adding another field to `App`.
    pub(crate) active_sync: crate::reconnect::ActiveSync,
}

/// One session's stop.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Stop {
    /// Asked at `at` (wall milliseconds, `App::now_ms`, the same in every window), until the
    /// server confirms within `CONFIRM_SECS`; `attempt` is its interrupt's.
    Asked { at: i64, attempt: Attempt },
    /// The server confirmed; it holds while the run's last step is still open.
    Confirmed,
}

/// What happens to a session's stop.
enum Event {
    /// Stop pressed, at `now` (wall milliseconds).
    Pressed { now: i64 },
    /// The run ended, or the server said it was already idle.
    Confirmed,
    /// Its interrupt failed (`attempt`'s answer).
    Failed { attempt: Attempt },
    /// `now` is past its confirmation window.
    Due { now: i64 },
    /// A run started; `waiting` says steer or compaction inbox work still waits to deliver.
    Started { waiting: bool },
    /// Resumed inbox work delivered, or a new prompt or step opened in the transcript.
    Resumed,
    /// A prompt went to the session, or a send failed before asking.
    Forgotten,
    /// Its last step closed after the confirmation (or a live run resumed), with no steer or
    /// compaction waiting to deliver.
    Closed,
}

#[derive(Debug, PartialEq)]
enum Effect {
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
    match (*stop, event) {
        // Confirmed, a stop holds while a steer waits for the resumed run; Stop pressed again
        // then (the waiting steer keeps the session busy) asks again.
        (None | Some(Stop::Confirmed), Event::Pressed { now }) => {
            let attempt = seq.next();
            *stop = Some(Stop::Asked { at: now, attempt });
            Effects::one(Effect::Interrupt(attempt))
        }
        (Some(Stop::Asked { .. }), Event::Confirmed) => {
            *stop = Some(Stop::Confirmed);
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
        (Some(Stop::Confirmed), Event::Started { waiting: true }) => Effects::none(),
        (Some(_), Event::Forgotten | Event::Started { .. })
        | (Some(Stop::Confirmed), Event::Closed | Event::Resumed) => {
            *stop = None;
            Effects::none()
        }
        _ => Effects::none(),
    }
}

impl Stops {
    /// Stopped, and its last step may still be open: it doesn't count as busy.
    pub fn has(&self, sid: &str) -> bool {
        self.by.contains_key(sid)
    }

    /// Stopped and not confirmed yet: a resync mustn't bring it back.
    pub fn pending(&self, sid: &str) -> bool {
        matches!(self.by.get(sid), Some(Stop::Asked { .. }))
    }

    /// Stopped and confirmed by the server: holds while the run's last step is open or resumed
    /// inbox work still waits to deliver.
    pub fn confirmed(&self, sid: &str) -> bool {
        matches!(self.by.get(sid), Some(Stop::Confirmed))
    }

    fn step(&mut self, sid: &str, event: Event) -> Effects<Effect> {
        let mut stop = self.by.get(sid).copied();
        let effects = step(&mut stop, &mut self.seq, event);
        match stop {
            Some(stop) => self.by.insert(sid.to_owned(), stop),
            None => self.by.remove(sid),
        };
        effects
    }

    /// `session.execution.started` in `sid`: keeps a confirmed stop while steer or compaction
    /// inbox work still waits to deliver into the resumed run.
    pub fn started(&mut self, sid: &str, waiting: bool) {
        self.step(sid, Event::Started { waiting });
    }

    /// Resumed work opened in `sid` (inbox delivery or a new transcript prompt/step): drops a
    /// confirmed stop held across `session.execution.started`.
    pub fn resumed(&mut self, sid: &str) -> bool {
        let had = self.confirmed(sid);
        self.step(sid, Event::Resumed);
        had && !self.by.contains_key(sid)
    }

    fn close(&mut self, sid: &str) -> bool {
        let had = self.confirmed(sid);
        self.step(sid, Event::Closed);
        had && !self.by.contains_key(sid)
    }

    /// A prompt went to `sid`: it's no longer being stopped.
    pub fn forget(&mut self, sid: &str) {
        self.step(sid, Event::Forgotten);
    }

    /// Non-mutating O(1) tri-state readiness probe for parked servers matching `stop::poll`
    /// (including `inbox_for`'s exact non-empty/waiting-notice filter and `Stop::Asked` deadlines).
    pub(crate) fn parked_readiness(
        &self,
        now_ms: i64,
        now_inst: rune::time::Instant,
        running: &std::collections::HashSet<String>,
        inboxes: &HashMap<String, opencode_kit::model::Inbox>,
        transcripts: &HashMap<String, opencode_kit::model::Transcript>,
    ) -> crate::tick::ParkedReadiness {
        use crate::tick::ParkedReadiness;
        if self.by.is_empty() {
            return ParkedReadiness::Idle;
        }
        let mut out = ParkedReadiness::Idle;
        for (sid, stop) in &self.by {
            let r = match *stop {
                Stop::Asked { at, .. } => {
                    if is_due(at, now_ms) {
                        return ParkedReadiness::ReadyNow;
                    }
                    let left = ((at - now_ms) as f64 / 1000.0 + CONFIRM_SECS).max(0.0);
                    ParkedReadiness::DueAt(now_inst + std::time::Duration::from_secs_f64(left))
                }
                Stop::Confirmed => {
                    // Exact same predicate as `App::inbox_for(sid).is_some_and(resuming)`.
                    let waiting = inboxes
                        .get(sid)
                        .filter(|i| !i.items.is_empty() || i.waiting_notices().next().is_some())
                        .is_some_and(resuming);
                    if !waiting && (running.contains(sid) || !transcripts.get(sid).is_some_and(opencode_kit::model::Transcript::busy)) {
                        return ParkedReadiness::ReadyNow;
                    }
                    ParkedReadiness::Idle
                }
            };
            out = out.merge(r);
        }
        out
    }

    /// A fresh active list also confirms sessions that ended while the event stream was away.
    pub fn reconcile(&mut self, active: &[String]) {
        let ended: Vec<String> = self.by.keys().filter(|id| !active.contains(id)).cloned().collect();
        for id in ended {
            self.step(&id, Event::Confirmed);
        }
    }
}

impl App {
    /// Stops only the open session, as Desktop does. The server cancels its blocking work;
    /// detached background helpers keep running and can be stopped from their own pages.
    pub fn stop(&mut self) {
        self.stop_tx(&mut rune::Tx::default());
    }

    /// Like [`Self::stop`], carrying the frame transaction so cancelling a pending session start
    /// settles back to the draft tab cleanly.
    pub fn stop_tx(&mut self, tx: &mut rune::Tx) {
        let Route::Session { id: sid, .. } = (*self.route).clone() else { return };
        if self.cancel_start(&sid, tx) {
            return;
        }
        if !self.busy(&sid) || self.stops.pending(&sid) {
            return;
        }
        // The fixture and the storybook answer as a server would, a little later.
        let fixture = self.fixture_run.stage.is_some() || matches!(*self.source, Source::Fixture);
        let now = *self.now_ms;
        for effect in self.stops.step(&sid, Event::Pressed { now }) {
            let Effect::Interrupt(attempt) = effect else { continue };
            let asked = if fixture {
                self.fixture_interrupt(&sid);
                true
            } else {
                let ticket = Ticket { kind: TicketKind::Stop, session: sid.clone(), attempt: attempt.0 };
                self.write(Write::Tracked { ticket, write: Box::new(Write::Interrupt(sid.clone())) })
            };
            if asked {
                self.running.remove(&sid);
                // Working goes and the turn's actions turn back to Send: glide them.
                self.tail_moves(&sid);
                // A stop that comes before the model has answered takes the prompt back.
                crate::rewind::take_back::stopped(self, &sid);
            } else {
                self.stops.step(&sid, Event::Forgotten);
            }
        }
        if fixture {
            self.wake_at_playback();
        }
    }

    /// The fixture's server interrupting `sid`, as a live one does: what's already on its way
    /// lands, the rest of the run never comes, then its open step fails as interrupted and the
    /// run ends. Asked with `resume`, it starts the next run as that one settles and delivers the
    /// steers already waiting into it (`packages/core/src/session/execution.ts`, `interrupt`).
    fn fixture_interrupt(&mut self, sid: &str) {
        let on_the_way = *self.clock + ON_THE_WAY_SECS;
        self.fixture_run.playback.retain(|(at, _, d)| *at <= on_the_way || d["sessionID"].as_str() != Some(sid));
        let at = *self.clock + FIXTURE_SECS;
        let open = self.transcripts.get(sid).and_then(|t| match t.messages.last() {
            Some(Message::Assistant(a)) if a.completed.is_none() => Some(a.id.clone()),
            _ => None,
        });
        if let Some(step) = open {
            let error = json!({ "type": "aborted", "message": "Step interrupted" });
            self.schedule(at, "session.step.failed", json!({ "sessionID": sid, "assistantMessageID": step, "error": error }));
        }
        self.schedule(at, "session.execution.interrupted", json!({ "sessionID": sid, "reason": "user" }));
        let steers: Vec<String> = self.inbox_for(sid).map_or_else(Vec::new, |i| i.steering().map(|i| i.id.clone()).collect());
        let Some(last) = steers.last().cloned() else { return };
        let step = format!("{last}_resumed");
        self.schedule(at + 0.02, "session.execution.started", json!({ "sessionID": sid }));
        for id in steers {
            self.schedule(at + 0.04, "session.inbox.delivered", json!({ "sessionID": sid, "inboxID": id }));
        }
        self.schedule(at + 0.06, "session.step.started", json!({ "sessionID": sid, "assistantMessageID": step }));
    }

    /// Whether this session's stop is still waiting on the server.
    pub fn stopping(&self, id: &str) -> bool {
        self.stops.pending(id)
    }
}

/// Whether Escape stops the open session's run: it is one of `prompt.stop`'s keys, and the composer
/// is mounted and has focus while it runs or its stop settles (the escape stack's `Run` layer).
/// Disabled on subagent pages (`!s.has_composer()`, where `SubagentBar` stands in the composer's
/// place and Escape returns to the parent) and while a permission or question dock stands in the
/// composer's place (`packages/app/src/composer/model.ts:639-650`, where `prompt.stop` targets the
/// unmounted `editorElement`).
pub fn escape_stops(s: &App) -> bool {
    let Route::Session { id, .. } = &*s.route else { return false };
    if s.dock_shown() {
        return false;
    }
    if !session_view::composer::is_stop_shortcut(&rune::KeyEvent { key: rune::Key::Escape, mods: rune::Mods::default() }) {
        return false;
    }
    (s.has_composer() && s.composer.focused && (s.busy(id) || s.stopping(id))) || s.queue.starts.has_rollback(id)
}

/// Esc or ⌃G in the composer while the open session runs, as Desktop's: stops it. Also cancels a
/// pending session start back to the draft tab. Again while a running stop settles, it does nothing
/// more (Esc doesn't fall through and leave the composer).
pub fn key(s: &mut App, ev: &rune::KeyEvent, tx: &mut rune::Tx) -> bool {
    let Route::Session { id, .. } = (*s.route).clone() else { return false };
    if s.dock_shown() || !session_view::composer::is_stop_shortcut_tx(ev, tx) {
        return false;
    }
    if s.queue.starts.has_rollback(&id) {
        press(s, tx);
        return true;
    }
    if !s.has_composer() || !s.composer.focused {
        return false;
    }
    if s.busy(&id) {
        press(s, tx);
        return true;
    }
    s.stopping(&id)
}

/// A press of Stop: everything it changes starts in this frame. Stop's square shrinks into
/// Send's arrow, Working goes, and Interrupted rises into its place ([`interrupted`]).
pub fn press(s: &mut App, tx: &mut rune::Tx) {
    s.stop_tx(tx);
}

/// Whether steer or compaction work waits in `inbox` for the resumed run to deliver it.
pub fn resuming(inbox: &opencode_kit::model::Inbox) -> bool {
    inbox.steering().next().is_some() || inbox.compaction.is_some()
}

/// The server ended `sid`'s run.
pub fn confirmed(s: &mut App, sid: &str) {
    s.stops.step(sid, Event::Confirmed);
}

/// Stop `attempt`'s interrupt failed (`Incoming::Settled`): when it's still the session's stop,
/// the run shows again and the toast says why.
pub fn failed(s: &mut App, sid: &str, attempt: u32, e: &opencode_kit::wire_error::WireError) {
    for effect in s.stops.step(sid, Event::Failed { attempt: Attempt(attempt) }) {
        if effect == (Effect::Resume { failed: true }) {
            s.running.insert(sid.to_owned());
            s.tail_moves(sid);
            crate::rewind::take_back::forget(s, sid);
            crate::windows::peer::touch(s);
            crate::status_toast::failed_wire(s, opencode_i18n::t!("rune.stop.failed"), e);
        }
    }
}

/// Each frame: a stop the server hasn't confirmed in time shows the run again and re-reads
/// what's running; a confirmed one ends once its last step closes (or a live run is active with
/// nothing waiting to resume). True when a run came back or a confirmed stop closed.
pub fn poll(s: &mut App, _clock: f64, tx: &mut rune::Tx) -> bool {
    let stops = rune::Tracked::untracked(&s.stops);
    if stops.by.is_empty() {
        return false;
    }
    let now = *s.now_ms;
    let mut due = Vec::new();
    let mut closing = Vec::new();
    for (sid, stop) in &stops.by {
        match *stop {
            Stop::Asked { at, .. } if is_due(at, now) => due.push(sid.clone()),
            Stop::Confirmed => {
                // The interrupt resumes with steer or compaction work already waiting: until that
                // work delivers or opens its turn, the stopped turn stays interrupted rather than
                // reading as busy again.
                let waiting = s.inbox_for(sid).is_some_and(resuming);
                if !waiting && (s.running.contains(sid) || !s.transcripts.get(sid).is_some_and(|t| t.busy())) {
                    closing.push(sid.clone());
                }
            }
            Stop::Asked { .. } => {}
        }
    }
    let mut late = false;
    for sid in due {
        for effect in s.stops.step(&sid, Event::Due { now }) {
            if effect == (Effect::Resume { failed: false }) {
                late = true;
                s.running.insert(sid.clone());
                s.tail_moves(&sid);
                let why = if crate::reconnect::down(s) { opencode_i18n::t!("rune.stop.unreachable") } else { opencode_i18n::t!("rune.stop.unconfirmed") };
                crate::status_toast::fail(s, why, "");
            }
        }
    }
    let mut closed = false;
    for sid in closing {
        if s.stops.close(&sid) {
            closed = true;
            s.tail_moves(&sid);
        }
    }
    if late {
        crate::reconnect::request_active(s, false);
    }
    if late || closed {
        crate::windows::peer::touch(s);
    }
    let left = |st: &Stop| match *st { Stop::Asked { at, .. } => Some((at - now) as f64 / 1000.0 + CONFIRM_SECS), Stop::Confirmed => None };
    if let Some(next) = rune::Tracked::untracked(&s.stops).by.values().filter_map(left).reduce(f64::min) {
        tx.wake_after(std::time::Duration::from_secs_f64(next.max(0.0)));
    }
    late || closed
}

