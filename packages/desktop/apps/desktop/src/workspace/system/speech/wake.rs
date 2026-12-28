//! Keyed earliest-deadline wake tracking and late-reply quiet settlement for assistive speech.

use std::cell::Cell;

use rune::{LiveRegion, Tx, WakeKey};

use super::{Listening, Mode, SPEECH, Say, open_session, split};
use crate::App;

/// Unique even ASCII `WakeKey` (`b"spch_plp"`, LSB `0`) for speech quiet-window deadlines.
const SPEECH_POLL_WAKE_KEY: WakeKey = WakeKey::new(0x7370_6368_5f70_6c70);
/// How long late text deltas must pause after `session.execution.succeeded` before announcing once.
const REPLY_QUIET: f64 = 0.25;

#[derive(Debug)]
pub(super) struct PendingReply { pub(super) session: String, pub(super) saw_delta_at: Option<f64> }

pub(super) fn earliest(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a.filter(|d| d.is_finite()), b.filter(|d| d.is_finite())) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, y) => x.or(y),
    }
}

pub(super) fn disarm(armed: &Cell<Option<f64>>, tx: &mut Tx) {
    if armed.take().is_some() { tx.cancel_wake(SPEECH_POLL_WAKE_KEY); }
}

pub(super) fn sync(armed: &Cell<Option<f64>>, now: f64, due: Option<f64>, tx: &mut Tx) {
    if now.is_finite() && let Some(at) = due.filter(|d| d.is_finite()) {
        let clock = tx.clock();
        if armed.get().is_some_and(|prev| prev > clock && prev.to_bits() == at.to_bits()) { return; }
        armed.set(Some(at));
        tx.wake_at_key(SPEECH_POLL_WAKE_KEY, at);
        return;
    }
    disarm(armed, tx);
}

fn finish_reply(l: &mut Listening, reply: String) {
    let done = opencode_i18n::t!("rune.a11y.done");
    l.queued.retain(|s| s.words != done);
    l.queued.push(Say { words: opencode_i18n::t!("rune.a11y.replied", reply = reply), how: LiveRegion::Polite });
    l.awaiting_reply = None;
}

pub(super) fn on_text_event(app: &mut App, ty: &str, sid: &str) {
    if ty == "session.text.ended" {
        if let Some(reply) = split::reply_summary(app, sid) && let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode {
            finish_reply(l, reply);
        }
        return;
    }
    let now = *app.clock;
    if !matches!(&app.kernel.slots.untracked(&SPEECH).mode, Mode::Listening(l) if l.awaiting_reply.as_ref().is_some_and(|p| p.session == sid && p.saw_delta_at != Some(now))) { return; }
    if let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode && let Some(p) = &mut l.awaiting_reply && p.session == sid {
        p.saw_delta_at = Some(now);
    }
}

pub(super) fn pending_reply(app: &mut App, now: f64) -> Option<f64> {
    let state = match &app.kernel.slots.untracked(&SPEECH).mode {
        Mode::Listening(l) => l.awaiting_reply.as_ref().map(|p| (p.session.clone(), p.saw_delta_at)),
        Mode::Silent(_) => None,
    };
    let (session, saw_delta_at) = state?;
    if open_session(app) != Some(session.as_str()) {
        if let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode { l.awaiting_reply = None; }
        return None;
    }
    let at = saw_delta_at?;
    if now - at < REPLY_QUIET { return Some(at + REPLY_QUIET); }
    let reply = split::reply_summary(app, &session);
    if let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode {
        if let Some(reply) = reply { finish_reply(l, reply); }
        else if let Some(p) = &mut l.awaiting_reply && p.session == session { p.saw_delta_at = None; }
    }
    None
}
