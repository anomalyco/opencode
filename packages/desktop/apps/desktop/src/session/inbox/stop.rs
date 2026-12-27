//! Stop lands on the press. In the same frame the open session leaves `running`
//! and its unfinished steps stop counting as busy, so Stop turns back into Send, Working goes
//! and the composer takes the next prompt; then the server is asked to interrupt it, with
//! `resume`, as Desktop's composer asks (`session/composer/adapter.ts:56-60`; `composer/machine.ts`
//! `stop` → `interrupt`), so steers already waiting run next. Its execution end, already-idle
//! reply or idle snapshot confirms the stop. An interrupt that fails, or that the server hasn't
//! confirmed within `opencode_runtime::machines::stop::CONFIRM_SECS`, puts the run back and says so. Each stop has its attempt,
//! which its interrupt's answer carries back (`Ticket`), so the answer to an earlier stop never
//! touches a later one.

use opencode_kit::client::{Ticket, TicketKind, Write};
use opencode_kit::model::Message;
use opencode_runtime::machines::stop::{Effect, Event, HeldReconcile, Readiness, StopMachine, epoch_reaches};
use rune::machine::Attempt;
use serde_json::json;

use crate::send_failed::{Log as SendLog, Phase as SendPhase, State as SendState};
use crate::{App, Route, Source};

/// How long the fixture's server takes to confirm one.
pub const FIXTURE_SECS: f64 = 1.2;
/// How much of the fixture's stream was already on its way when the stop went out.
const ON_THE_WAY_SECS: f64 = 0.3;

/// The sessions being stopped, in the server's copy (`windows::peer`): a stop one window
/// pressed holds in all of them.
#[derive(Default)]
pub struct Stops {
    inner: StopMachine,
    /// `/api/session/active` sync & retry state shared across the server's windows
    /// (`reconnect::ActiveSync`). Stored here rather than adding another field to `App`.
    pub(crate) active_sync: crate::reconnect::ActiveSync,
}

impl std::ops::Deref for Stops {
    type Target = StopMachine;
    fn deref(&self) -> &Self::Target { &self.inner }
}

impl std::ops::DerefMut for Stops {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.inner }
}

impl Stops {
    /// Parked servers retire confirmations and honor the same deadlines as poll.
    pub(crate) fn parked_readiness(&self, now_ms: i64, now_inst: rune::time::Instant) -> crate::tick::ParkedReadiness {
        match self.inner.readiness(now_ms, now_inst) {
            Readiness::Idle => crate::tick::ParkedReadiness::Idle,
            Readiness::ReadyNow => crate::tick::ParkedReadiness::ReadyNow,
            Readiness::DueAt(at) => crate::tick::ParkedReadiness::DueAt(at),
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
        if let Some((prompt, already_started)) = self.in_flight_prompt_to_hold(&sid, fixture) {
            let default_min = rune::Tracked::untracked(&self.stops).active_sync.current_epoch().wrapping_add(1);
            let default_accepted = rune::Tracked::untracked(&self.unsent).state(&prompt) == Some(SendState::Accepted);
            self.stops.step(&sid, Event::Hold {
                now,
                prompt: Some(prompt.clone()),
                started: already_started.then_some(now),
            });
            self.stops.init_held_epoch(&sid, &prompt, default_min, default_accepted);
            if already_started && rune::Tracked::untracked(&self.running).contains(&sid) {
                self.running.remove(&sid);
            }
            self.tail_moves(&sid);
            crate::speech::note_stopping(self, &sid);
            crate::windows::peer::touch(self);
            return;
        }
        let prompt = self.transcripts.get(&sid).and_then(|t| t.messages.iter().rev().find_map(|m| match m {
            Message::User { id, .. } => Some(id.clone()),
            _ => None,
        }));
        for effect in self.stops.step(&sid, Event::Pressed { now, prompt }) {
            let Effect::Interrupt(attempt) = effect else { continue };
            self.send_interrupt(&sid, attempt, fixture);
        }
        if fixture {
            self.wake_at_playback();
        }
    }

    /// Returns `(prompt_id, already_started)` when an unpromoted idle send (checked first so a
    /// pending follow-up steer or `execution.started` cannot bypass the hold) is still `Sending`
    /// or `Accepted`, or — when none is tracked — when `sid` is idle and its last settled user
    /// prompt is still `Sending` or `Accepted`.
    fn in_flight_prompt_to_hold(&mut self, sid: &str, fixture: bool) -> Option<(String, bool)> {
        if fixture {
            return None;
        }
        let running = self.running.contains(sid);
        if let Some(idle_pid) = rune::Tracked::untracked(&self.stops).idle_send(sid).map(str::to_owned) {
            if is_pending_promotion(&self.unsent, &idle_pid) {
                return Some((idle_pid, running));
            }
            self.stops.clear_idle_send(sid, Some(&idle_pid));
        }
        if !running
            && !self.steers_waiting(sid)
            && let Some(Message::User { id, .. }) = self.last_settled_for(sid)
            && is_pending_promotion(&self.unsent, id)
        {
            return Some((id.clone(), false));
        }
        None
    }

    fn send_interrupt(&mut self, sid: &str, attempt: Attempt, fixture: bool) {
        let asked = if fixture {
            self.fixture_interrupt(sid);
            true
        } else {
            let ticket = Ticket { kind: TicketKind::Stop, session: sid.to_owned(), attempt: attempt.0 };
            self.write(Write::Tracked { ticket, write: Box::new(Write::Interrupt(sid.to_owned())) })
        };
        if asked {
            if rune::Tracked::untracked(&self.running).contains(sid) {
                self.running.remove(sid);
            }
            // Working goes and the turn's actions turn back to Send: glide them.
            self.tail_moves(sid);
            crate::speech::note_stopping(self, sid);
        } else {
            self.stops.step(sid, Event::Forgotten);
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
        if !tx.key_repeat() {
            press(s, tx);
        }
        return true;
    }
    if !s.has_composer() || !s.composer.focused {
        return false;
    }
    if s.busy(&id) {
        if !tx.key_repeat() {
            press(s, tx);
        }
        return true;
    }
    s.stopping(&id)
}

/// A press of Stop: everything it changes starts in this frame. Stop's square shrinks into
/// Send's arrow, Working goes, and Interrupted rises into its place ([`interrupted`]).
pub fn press(s: &mut App, tx: &mut rune::Tx) {
    s.stop_tx(tx);
}

/// A late negative reply (`!interrupted`) must not confirm a newer Stop.
pub fn acknowledged(s: &mut App, sid: &str, attempt: u32, interrupted: bool) {
    if !interrupted && s.stops.is_asked_attempt(sid, Attempt(attempt)) {
        confirmed(s, sid);
    }
}

/// The server ended `sid`'s run. Always retires a hold already proved promoted by a transcript
/// page (without sending an interrupt); otherwise drops a started hold only when its prompt is no
/// longer pending promotion, so an unrelated execution ending cannot discard the hold.
pub fn confirmed(s: &mut App, sid: &str) {
    let drop_pid = {
        let stops = rune::Tracked::untracked(&s.stops);
        if let Some(pid) = stops.promoted_held_prompt(sid) {
            Some(Some(pid.to_owned()))
        } else if stops.has_started_hold(sid)
            && stops.held_prompt(sid).is_none_or(|pid| !is_pending_promotion(rune::Tracked::untracked(&s.unsent), pid))
        {
            Some(stops.held_prompt(sid).map(str::to_owned))
        } else {
            None
        }
    };
    if let Some(pid) = drop_pid {
        s.stops.step(sid, Event::SendFailed);
        if let Some(pid) = pid.as_deref() {
            s.stops.clear_idle_send(sid, Some(pid));
        }
        s.tail_moves(sid);
        crate::windows::peer::touch(s);
        return;
    }
    s.stops.step(sid, Event::Confirmed);
}

/// Whether `pid` is actively being dispatched before server acceptance (in-flight HTTP write,
/// preparing attachments, or an online `Waiting` placeholder such as split-WASM before the inbox
/// chunk loads) or was already accepted by the server. Excludes offline or retrying `Waiting`
/// entries that carry a non-empty reason.
pub(crate) fn is_pending_promotion(unsent: &SendLog, pid: &str) -> bool {
    unsent.get(pid).is_some_and(|s| match &s.phase {
        SendPhase::Sending { .. } | SendPhase::Preparing | SendPhase::Accepted => true,
        SendPhase::Waiting { why } => why.is_empty(),
        SendPhase::Unconfirmed { .. } | SendPhase::Failed { .. } => false,
    })
}

/// Refreshes `min_active_epoch` once when `prompt_id` first transitions to `Accepted`, so an
/// `Incoming::Active` snapshot dispatched before acceptance cannot erase it.
pub(crate) fn note_idle_send_accepted(s: &mut App, sid: &str, prompt_id: &str) {
    let min_epoch = {
        let stops = rune::Tracked::untracked(&s.stops);
        if !stops.needs_idle_send_accepted(sid, prompt_id) {
            return;
        }
        stops.active_sync.current_epoch().wrapping_add(1)
    };
    s.stops.mark_idle_send_accepted(sid, prompt_id, min_epoch);
}

/// Drops unpromoted idle sends for sessions absent from the authoritative (pre-filter) active set
/// unless their prompt is still `Sending` / `Waiting`, or is `Accepted` with an armed post-failure
/// grace window or a `min_active_epoch` newer than `snapshot_epoch`. Leaves `Stop::Holding` untouched.
pub(crate) fn reconcile_idle_sends(
    s: &mut App,
    active: &std::collections::HashSet<String>,
    snapshot_epoch: u64,
) {
    let unsent = rune::Tracked::untracked(&s.unsent);
    let keep = |sid: &str, pid: &str, min_active_epoch: u64, grace_armed: bool| {
        active.contains(sid)
            || match unsent.state(pid) {
                Some(SendState::Sending | SendState::Waiting) => true,
                Some(SendState::Accepted) => grace_armed || !epoch_reaches(snapshot_epoch, min_active_epoch),
                Some(SendState::Unconfirmed | SendState::Failed) | None => false,
            }
    };
    if rune::Tracked::untracked(&s.stops).any_idle_send(|sid, pid, min, armed| !keep(sid, pid, min, armed)) {
        s.stops.retain_idle_send(keep);
    }
}

/// Updates every held stop's pre-suppression `server_running` flag from the authoritative
/// (pre-filter) `Incoming::Active` snapshot, and settles any hold already proved promoted by a
/// transcript page while `active_sync` was unsynced. Idle snapshots predating a hold's
/// `min_active_epoch` are skipped.
pub(crate) fn reconcile_held_stops(
    s: &mut App,
    active: &std::collections::HashSet<String>,
    snapshot_epoch: u64,
) {
    let actions = {
        let stops = rune::Tracked::untracked(&s.stops);
        if stops.is_empty() {
            return;
        }
        stops.held_reconcile_plan(snapshot_epoch, |sid| active.contains(sid))
    };
    for action in actions {
        match action {
            HeldReconcile::Settle { sid, prompt, running: true } => send_settled(s, &sid, &prompt),
            HeldReconcile::Settle { sid, prompt, running: false } => send_failed(s, &sid, &prompt),
            HeldReconcile::SetServerRunning { sid, running } => {
                s.stops.set_held_server_running(&sid, running);
            }
            HeldReconcile::RefreshActive => crate::reconnect::request_active(s, false),
        }
    }
}

/// Clears an unpromoted idle send and settles (or defers) any matching held stop once a server
/// page proves it already landed in the transcript.
pub(crate) fn reconcile_page(s: &mut App, sid: &str, messages: &[Message]) -> bool {
    let (idle_hit, held_hit, server_running, synced, fresh) = {
        let stops = rune::Tracked::untracked(&s.stops);
        let has_msg = |pid: &str| messages.iter().any(|m| m.id() == pid);
        let idle = stops.idle_send(sid).filter(|pid| has_msg(pid)).map(str::to_owned);
        let held = stops.held_prompt(sid).filter(|pid| has_msg(pid)).map(str::to_owned);
        let synced = stops.active_sync.synced();
        let fresh = synced && stops.held_epoch_reached(sid);
        (idle, held, stops.held_server_running(sid), synced, fresh)
    };
    if idle_hit.is_none() && held_hit.is_none() {
        return false;
    }
    let mut changed = false;
    if let Some(pid) = idle_hit.as_deref() {
        s.stops.clear_idle_send(sid, Some(pid));
        changed = true;
    }
    if let Some(pid) = held_hit.as_deref() {
        if !synced {
            changed |= s.stops.mark_held_page_promoted(sid, pid);
        } else if rune::Tracked::untracked(&s.running).contains(sid) || server_running {
            send_settled(s, sid, pid);
            changed = true;
        } else if fresh {
            send_failed(s, sid, pid);
            changed = true;
        } else {
            changed |= s.stops.mark_held_page_promoted(sid, pid);
            crate::reconnect::request_active(s, false);
        }
    }
    changed
}

/// Reconciles an unpromoted idle send against an accepted inbox snapshot: records first acceptance
/// when still present, or clears an inbox-backed entry that disappeared while not running.
pub(crate) fn reconcile_inbox_snapshot(s: &mut App, sid: &str) {
    let Some(pid) = rune::Tracked::untracked(&s.stops).idle_send(sid).map(str::to_owned) else {
        return;
    };
    let in_inbox = rune::Tracked::untracked(&s.inboxes)
        .get(sid)
        .is_some_and(|ib| ib.items.iter().any(|item| item.id == pid));
    let (state, is_inbox_send) = {
        let unsent = rune::Tracked::untracked(&s.unsent);
        (unsent.state(&pid), unsent.get(&pid).is_none_or(|entry| entry.inbox))
    };
    if in_inbox {
        if state == Some(SendState::Accepted) {
            note_idle_send_accepted(s, sid, &pid);
        }
        return;
    }
    if !rune::Tracked::untracked(&s.running).contains(sid)
        && !matches!(state, Some(SendState::Sending | SendState::Waiting))
        && is_inbox_send
    {
        s.stops.clear_idle_send(sid, Some(&pid));
    }
}

/// Sends a held stop's interrupt once its matching in-flight prompt is promoted.
pub(crate) fn send_settled(s: &mut App, sid: &str, prompt_id: &str) {
    if rune::Tracked::untracked(&s.stops).has_idle_send(sid, Some(prompt_id)) {
        s.stops.clear_idle_send(sid, Some(prompt_id));
    }
    if !rune::Tracked::untracked(&s.stops).holding(sid, prompt_id) {
        return;
    }
    let now = *s.now_ms;
    for effect in s.stops.step(sid, Event::SendSettled { now }) {
        let Effect::Interrupt(attempt) = effect else { continue };
        s.send_interrupt(sid, attempt, false);
    }
}

/// Drops the optimistic transcript echo and `unsent` record of an unpromoted idle send after the
/// server confirms `session.inbox.cancelled`, and interrupts a still-running pre-promotion
/// execution so the runner does not advance into an empty step once preparation finishes.
pub(crate) fn drop_cancelled_idle_send(s: &mut App, sid: &str, prompt_id: &str) -> bool {
    if !rune::Tracked::untracked(&s.stops).has_idle_send(sid, Some(prompt_id)) {
        return false;
    }
    if rune::Tracked::untracked(&s.unsent).get(prompt_id).is_some() {
        let _ = s.unsent.take(prompt_id);
    }
    if s.composer_ext.attach.echoes.iter().any(|e| e.1 == prompt_id) {
        s.composer_ext.attach.echoes.retain(|e| e.1 != prompt_id);
    }
    let pos = rune::Tracked::untracked(&s.transcripts)
        .get(sid)
        .and_then(|t| t.messages.iter().position(|m| m.id() == prompt_id));
    let removed = if let Some(pos) = pos {
        let now_empty = s.transcript_edits.edit(&mut s.transcripts, sid, |t| {
            t.messages.retain(|m| m.id() != prompt_id);
            t.bump_structural_rev();
            (Some(pos), t.messages.is_empty() && !t.has_cold())
        });
        if now_empty == Some(true) && !rune::Tracked::untracked(&s.pages).sync.live(sid) {
            s.transcript_edits.remove(&mut s.transcripts, sid);
            if rune::Tracked::untracked(&s.launch).cold_transcripts.contains_key(sid) {
                s.launch.cold_transcripts.remove(sid);
            }
        }
        true
    } else {
        false
    };
    let should_interrupt = {
        let stops = rune::Tracked::untracked(&s.stops);
        (rune::Tracked::untracked(&s.running).contains(sid) || stops.held_server_running(sid))
            && (!stops.pending(sid) || stops.is_holding(sid))
    };
    if should_interrupt && matches!(*s.source, Source::Live { allow_send: true, .. }) {
        let _ = s.write(Write::Interrupt(sid.to_owned()));
    }
    removed
}

/// Drops a held stop silently when its in-flight prompt is definitely rejected, cancelled, or never sent.
pub(crate) fn send_failed(s: &mut App, sid: &str, prompt_id: &str) {
    if rune::Tracked::untracked(&s.stops).has_idle_send(sid, Some(prompt_id)) {
        s.stops.clear_idle_send(sid, Some(prompt_id));
    }
    if !rune::Tracked::untracked(&s.stops).holding(sid, prompt_id) {
        return;
    }
    s.stops.step(sid, Event::SendFailed);
    s.tail_moves(sid);
    crate::windows::peer::touch(s);
}

/// Stop `attempt`'s interrupt failed (`Incoming::Settled`): when it's still the session's stop,
/// the run shows again and the toast says why.
pub fn failed(s: &mut App, sid: &str, attempt: u32, e: &opencode_kit::wire_error::WireError) {
    for effect in s.stops.step(sid, Event::Failed { attempt: Attempt(attempt) }) {
        if effect == (Effect::Resume { failed: true }) {
            s.running.insert(sid.to_owned());
            s.tail_moves(sid);
            crate::windows::peer::touch(s);
            crate::status_toast::failed_wire(s, opencode_i18n::t!("rune.stop.failed"), e);
        }
    }
}

/// Each frame: a stop the server hasn't confirmed in time shows the run again and re-reads
/// what's running. One held for a prompt that can still be delivered keeps waiting, however long
/// that takes (a slow plugin hook, plugins reloading after a restart). A terminal event is
/// definitive: an interrupted execution can leave a user prompt or an unfinished assistant at the
/// tail indefinitely.
pub fn poll(s: &mut App) -> bool {
    let stops = rune::Tracked::untracked(&s.stops);
    if stops.is_empty() && !stops.has_expiring_idle_send() {
        return false;
    }
    let now = *s.now_ms;
    let (due, closing) = stops.due_and_closing(now);
    let expired_idle = stops.due_idle_sends(now);
    let mut late = false;
    let mut refresh = false;
    for sid in due {
        let held_prompt = rune::Tracked::untracked(&s.stops).held_prompt(&sid).map(str::to_owned);
        let in_flight = held_prompt.as_deref().is_some_and(|pid| {
            let unsent = rune::Tracked::untracked(&s.unsent);
            is_pending_promotion(unsent, pid)
                && (unsent.state(pid) != Some(SendState::Accepted)
                    || rune::Tracked::untracked(&s.stops).held_server_running(&sid))
        });
        // The run it waits on can end while the event stream is away: the next check needs to know.
        refresh |= in_flight;
        for effect in s.stops.step(&sid, Event::Due { now, in_flight }) {
            match effect {
                Effect::Resume { failed: false } => {
                    late = true;
                    s.running.insert(sid.clone());
                    s.tail_moves(&sid);
                    let why = if crate::reconnect::down(s) { opencode_i18n::t!("rune.stop.unreachable") } else { opencode_i18n::t!("rune.stop.unconfirmed") };
                    crate::status_toast::fail(s, why, "");
                }
                Effect::HoldExpired => {
                    late = true;
                    s.tail_moves(&sid);
                    let still_in_flight = held_prompt.as_deref().is_some_and(|pid| {
                        matches!(
                            rune::Tracked::untracked(&s.unsent).state(pid),
                            Some(SendState::Sending | SendState::Accepted | SendState::Unconfirmed),
                        )
                    });
                    if still_in_flight {
                        let why = if crate::reconnect::down(s) { opencode_i18n::t!("rune.stop.unreachable") } else { opencode_i18n::t!("rune.stop.unconfirmed") };
                        crate::status_toast::fail(s, why, "");
                    }
                }
                Effect::Interrupt(_) | Effect::Resume { failed: true } => {}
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
    for sid in expired_idle {
        s.stops.clear_idle_send(&sid, None);
        closed = true;
        s.tail_moves(&sid);
    }
    if late || refresh {
        crate::reconnect::request_active(s, false);
    }
    if late || closed {
        crate::windows::peer::touch(s);
    }
    late || closed
}
