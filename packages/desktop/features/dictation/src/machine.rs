//! Explicit dictation state machine (`Idle` → `Starting` → `Listening` → `Finishing` → `Ready` → `Idle`
//! or `Failed`), matching the iOS composer dictation phases.

use std::sync::mpsc::Sender;

use hex_client::{Cmd, Heard, Presence, Problem};
use rune::machine::Attempt;

use crate::watch::Backend;
use crate::{Dictation, DictationTarget, ERROR_TIMEOUT, FINISH_LIMIT, HOLD, HoldKey, PREPARING_AFTER, SubmitKind};

/// Active push-to-talk hold: when the shortcut went down and the exact key that started it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Hold {
    pub(crate) at: f64,
    pub(crate) key: HoldKey,
}

/// Whether a failed dictation's notice is still shown (a fix popover), or only the red mic
/// remains (dismissed until the next attempt, typing, send, or Escape).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    Shown,
    Hidden,
}

/// Where a dictation is, the machine every press, key and word from Hex goes through ([`step`]).
/// A press starts capture. After finishing, the words wait in `Ready` until the same editor
/// can accept them. Esc goes back to `Idle` from any active phase, and Hex or the microphone
/// refusing goes to `Failed`. Desktop has no dictation of its own; the phases are the iOS
/// app's, and each carries only what it needs: a recording's attempt fences what an earlier
/// one's thread still says, and a held shortcut's press time and key live only while the
/// microphone is open.
pub(crate) enum Phase {
    Idle,
    /// Pressed: Hex is starting, or taking the microphone. `slow` once that has taken
    /// `PREPARING_AFTER`, so "Preparing dictation…" shows.
    Starting { rec: Rec, slow: bool, hold: Option<Hold> },
    /// Hex is listening; `heard` is the words so far, when its model sends them. `hold`: when
    /// the shortcut that started it went down and which key started it, while still held.
    Listening { rec: Rec, heard: Option<Words>, hold: Option<Hold> },
    /// Stopped at `stopped`; the words are coming, and go out with a send when Send or ⏎ (`Some`)
    /// finished it. The words so far stay until they land.
    Finishing { rec: Rec, heard: Option<Words>, stopped: f64, send: Option<SubmitKind> },
    /// The worker is done. Keep its answer, without a timer, until its own editor can take it.
    Ready { target: Box<DictationTarget<'static>>, words: String, delivery: Delivery },
    /// What went wrong, until dismissed, typed over, retried, sent, or (when `until` is set for
    /// transient no-fix errors like "Hex heard nothing") expired. `notice` is Shown for a fix
    /// popover still open, Hidden after it was dismissed while the red mic stays.
    Failed { problem: Problem, until: Option<f64>, notice: Notice },
}

pub(crate) enum Delivery {
    Final { send: Option<SubmitKind>, preview_drawn: bool },
    /// The finish deadline expired. Recover the partial as a draft only.
    TimedOut,
}

/// Words so far: `stable` won't change, `tentative` may.
#[derive(Clone)]
pub(crate) struct Words {
    pub(crate) stable: String,
    pub(crate) tentative: String,
}

/// Which backend drives an active recording.
pub(crate) enum RecBackend {
    /// In-process fake Hex for headless runs, scenes, fixtures, and storybook.
    Fake,
    /// Hex backend selected; waiting for its worker thread to attach via [`Event::ThreadStarted`].
    Starting,
    /// Live Hex thread with its command channel and whether it holds a window waker.
    Hex { cmd: Sender<Cmd>, wakes: bool },
}

/// One recording: its attempt, when the press started it, and its backend transport.
pub(crate) struct Rec {
    pub(crate) attempt: Attempt,
    pub(crate) target: Box<DictationTarget<'static>>,
    pub(crate) since: f64,
    pub(crate) covered_until: Option<f64>,
    pub(crate) backend: RecBackend,
    /// Remains zero if the partial and final transcript arrived before a preview was drawn.
    pub(crate) preview: rune::Live<[f32; 4]>,
}

impl Rec {
    fn partial(&self, stable: String, tentative: String) -> Option<Words> {
        if stable.is_empty() && tentative.is_empty() {
            // The preview unmounts. A new partial and the final transcript can
            // arrive together, before another line has a chance to paint.
            self.preview.set([0.0; 4]);
            return None;
        }
        Some(Words { stable, tentative })
    }

    pub(crate) fn is_fake(&self) -> bool {
        matches!(self.backend, RecBackend::Fake)
    }

    pub(crate) fn wakes(&self) -> bool {
        matches!(self.backend, RecBackend::Fake | RecBackend::Hex { wakes: true, .. })
    }

    pub(crate) fn needs_waker(&self) -> bool {
        matches!(self.backend, RecBackend::Hex { wakes: false, .. })
    }

    pub(crate) fn cmd(&self) -> Option<&Sender<Cmd>> {
        match &self.backend {
            RecBackend::Hex { cmd, .. } => Some(cmd),
            RecBackend::Fake | RecBackend::Starting => None,
        }
    }

    pub(crate) fn into_cmd(self) -> Option<Sender<Cmd>> {
        match self.backend {
            RecBackend::Hex { cmd, .. } => Some(cmd),
            RecBackend::Fake | RecBackend::Starting => None,
        }
    }
}

/// What reaches the machine.
pub(crate) enum Event {
    /// Latch the editor on the first press, before any words arrive.
    Start { now: f64, hold: Option<HoldKey>, target: Box<DictationTarget<'static>> },
    Stop { now: f64 },
    /// The shortcut came up.
    Release { now: f64 },
    /// Send or ⏎ (`kind` for ⌘⏎ / Alt+⏎).
    Submit { now: f64, kind: SubmitKind },
    Escape,
    /// The Hex worker thread for `attempt` started, with its command channel and waker flag.
    ThreadStarted { attempt: Attempt, cmd: Sender<Cmd>, wakes: bool },
    /// The window waker became available after frame 0 and was adopted for the active Hex thread.
    WakerReady,
    /// A frame tick at `now`: marks slow starts and times out stalled finishes when no new
    /// events arrived (`heard_empty`).
    Tick { now: f64, heard_empty: bool },
    /// Clears a failed dictation error back to idle.
    DismissError,
    /// Hides a failed dictation's notice while keeping the red mic until the next attempt.
    DismissNotice,
    /// Cancels any active recording and transitions to `Failed`.
    Fail { problem: Problem, now: f64 },
    /// Hex's thread (or the fake) heard something for `attempt` at frame clock `now`.
    Heard { attempt: Attempt, heard: Heard, now: f64 },
}

/// What the caller does about it.
pub(crate) enum Effect {
    /// Start the Hex worker thread for `attempt`.
    Start(Attempt),
    /// Tell the recording's Hex thread to stop (finish) and hand over the words.
    Stop,
    /// Cancel a recording's Hex thread after leaving an active phase.
    Cancel(Sender<Cmd>),
}

/// Whether [`Event::Tick`] at `now` would transition `d` (lets `poll` skip mutating `Tracked`).
pub(crate) fn tick_due(d: &Dictation, now: f64, heard_empty: bool) -> bool {
    match &d.phase {
        Phase::Starting { rec, slow: false, .. } => now - rec.since >= PREPARING_AFTER,
        Phase::Finishing { stopped, .. } => heard_empty && now + 1e-9 >= stopped + FINISH_LIMIT,
        _ => false,
    }
}

/// Whether the machine took the event.
pub(crate) fn step(d: &mut Dictation, event: Event) -> (bool, Option<Effect>) {
    match (std::mem::replace(&mut d.phase, Phase::Idle), event) {
        // Without Hex a press cannot start, so keep the standing failure and show its notice.
        (Phase::Failed { problem, until, notice }, Event::Start { .. }) if d.presence == Some(Presence::Missing) => {
            d.phase = Phase::Failed { problem, until, notice: Notice::Shown };
            (notice != Notice::Shown, None)
        }
        (Phase::Idle, Event::Start { .. }) if d.presence == Some(Presence::Missing) => {
            d.phase = Phase::Idle;
            (false, None)
        }
        (Phase::Idle | Phase::Failed { .. }, Event::Start { now, hold, target }) => {
            d.meter.reset_for_start();
            let attempt = d.seq.next();
            let fake = matches!(d.backend.get(), Some(Backend::Fake));
            let rec = Rec {
                attempt,
                since: now,
                covered_until: None,
                target,
                preview: rune::Live::new([0.0; 4]),
                backend: if fake { RecBackend::Fake } else { RecBackend::Starting },
            };
            let hold = hold.map(|key| Hold { at: now, key });
            d.phase = if fake && d.prepare <= 0.0 {
                Phase::Listening { rec, heard: None, hold }
            } else {
                Phase::Starting { rec, slow: false, hold }
            };
            (true, (!fake).then_some(Effect::Start(attempt)))
        }
        (Phase::Starting { rec, .. }, Event::Stop { now }) => finish(d, rec, None, now, None),
        (Phase::Listening { rec, heard, .. }, Event::Stop { now }) => finish(d, rec, heard, now, None),
        (Phase::Starting { rec, .. }, Event::Submit { now, kind }) => finish(d, rec, None, now, Some(kind)),
        (Phase::Listening { rec, heard, .. }, Event::Submit { now, kind }) => finish(d, rec, heard, now, Some(kind)),
        // A hold past `HOLD` was push-to-talk, so the recording finishes as the key comes up.
        (Phase::Starting { rec, hold: Some(Hold { at, .. }), .. }, Event::Release { now }) if now - at >= HOLD => finish(d, rec, None, now, None),
        (Phase::Listening { rec, heard, hold: Some(Hold { at, .. }) }, Event::Release { now }) if now - at >= HOLD => finish(d, rec, heard, now, None),
        (Phase::Starting { rec, slow, hold: Some(_) }, Event::Release { .. }) => {
            d.phase = Phase::Starting { rec, slow, hold: None };
            (true, None)
        }
        (Phase::Listening { rec, heard, hold: Some(_) }, Event::Release { .. }) => {
            d.phase = Phase::Listening { rec, heard, hold: None };
            (true, None)
        }
        // Return after a mic stop or hold release upgrades it to a send. Keep the first
        // explicit delivery mode and the original deadline; never stop the worker twice.
        (Phase::Finishing { rec, heard, stopped, send }, Event::Submit { kind, .. }) => {
            d.phase = Phase::Finishing { rec, heard, stopped, send: send.or(Some(kind)) };
            (true, None)
        }
        (Phase::Ready { target, words, mut delivery }, Event::Submit { kind, .. }) => {
            if let Delivery::Final { send, .. } = &mut delivery {
                send.get_or_insert(kind);
            }
            d.phase = Phase::Ready { target, words, delivery };
            (true, None)
        }
        (Phase::Ready { .. }, Event::Escape) => (true, None),
        (phase @ (Phase::Finishing { .. } | Phase::Ready { .. }), Event::Stop { .. }) => {
            d.phase = phase;
            (true, None)
        }
        // A send clears what went wrong, as iOS's does, and goes ahead.
        (Phase::Failed { .. }, Event::Submit { .. }) => (false, None),
        (Phase::Failed { .. }, Event::DismissError) => (true, None),
        (Phase::Failed { problem, until, notice: Notice::Shown }, Event::DismissNotice) => {
            d.phase = Phase::Failed { problem, until, notice: Notice::Hidden };
            (true, None)
        }
        (phase, Event::Fail { problem, now }) => {
            let cancel = match phase {
                Phase::Starting { rec, .. } | Phase::Listening { rec, .. } | Phase::Finishing { rec, .. } => rec.into_cmd(),
                Phase::Idle | Phase::Failed { .. } | Phase::Ready { .. } => None,
            };
            let until = problem.fix.is_none().then_some(now + ERROR_TIMEOUT);
            d.phase = Phase::Failed { problem, until, notice: Notice::Shown };
            (true, cancel.map(Effect::Cancel))
        }
        (Phase::Starting { rec, .. } | Phase::Listening { rec, .. } | Phase::Finishing { rec, .. }, Event::Escape) => {
            (true, rec.into_cmd().map(Effect::Cancel))
        }
        (mut phase, Event::ThreadStarted { attempt, cmd, wakes }) => {
            let matched = match &mut phase {
                Phase::Starting { rec, .. } | Phase::Listening { rec, .. } | Phase::Finishing { rec, .. } if rec.attempt == attempt => {
                    rec.backend = RecBackend::Hex { cmd, wakes };
                    true
                }
                _ => false,
            };
            d.phase = phase;
            (matched, None)
        }
        (mut phase, Event::WakerReady) => {
            let adopted = match &mut phase {
                Phase::Starting { rec, .. } | Phase::Listening { rec, .. } | Phase::Finishing { rec, .. } => match &mut rec.backend {
                    RecBackend::Hex { wakes, .. } if !*wakes => {
                        *wakes = true;
                        true
                    }
                    _ => false,
                },
                _ => false,
            };
            d.phase = phase;
            (adopted, None)
        }
        (Phase::Starting { rec, slow: false, hold }, Event::Tick { now, .. }) if now - rec.since >= PREPARING_AFTER => {
            d.phase = Phase::Starting { rec, slow: true, hold };
            (true, None)
        }
        (Phase::Finishing { rec, heard, stopped, .. }, Event::Tick { now, heard_empty: true }) if now + 1e-9 >= stopped + FINISH_LIMIT => {
            let words = match heard {
                // `heard` is owned here: append onto `stable`'s buffer instead of a fresh `format!`.
                Some(Words { mut stable, tentative }) => {
                    stable.push_str(&tentative);
                    stable
                }
                None => String::new(),
            };
            d.phase = Phase::Ready { target: rec.target, words, delivery: Delivery::TimedOut };
            let cancel = match rec.backend {
                RecBackend::Hex { cmd, .. } => Some(Effect::Cancel(cmd)),
                _ => None,
            };
            (true, cancel)
        }
        (phase, Event::Heard { attempt, heard, now }) => {
            if d_attempt(&phase) != Some(attempt) {
                d.phase = phase;
                return (false, None);
            }
            hear(d, phase, heard, now)
        }
        (phase, _) => {
            d.phase = phase;
            (false, None)
        }
    }
}

/// Into `Finishing`: the microphone stops and the words are coming.
fn finish(d: &mut Dictation, rec: Rec, heard: Option<Words>, now: f64, send: Option<SubmitKind>) -> (bool, Option<Effect>) {
    d.phase = Phase::Finishing { rec, heard, stopped: now, send };
    (true, Some(Effect::Stop))
}

fn d_attempt(phase: &Phase) -> Option<Attempt> {
    match phase {
        Phase::Starting { rec, .. } | Phase::Listening { rec, .. } | Phase::Finishing { rec, .. } => Some(rec.attempt),
        Phase::Idle | Phase::Failed { .. } | Phase::Ready { .. } => None,
    }
}

/// One thing the recording's thread heard, moving the phase on.
fn hear(d: &mut Dictation, phase: Phase, h: Heard, now: f64) -> (bool, Option<Effect>) {
    d.phase = match (phase, h) {
        (Phase::Starting { rec, hold, .. }, Heard::Ready) => Phase::Listening { rec, heard: None, hold },
        (Phase::Listening { rec, hold, .. }, Heard::Partial { stable, tentative }) => {
            Phase::Listening { heard: rec.partial(stable, tentative), rec, hold }
        }
        (Phase::Finishing { rec, heard, stopped, send }, Heard::Partial { stable, tentative }) => {
            if stable.is_empty() && tentative.is_empty() {
                d.phase = Phase::Finishing { rec, heard, stopped, send };
                return (false, None);
            }
            Phase::Finishing { heard: rec.partial(stable, tentative), rec, stopped, send }
        }
        (Phase::Finishing { rec, send, .. }, Heard::Words(words)) => {
            let [_, _, w, h] = rec.preview.get();
            let delivery = Delivery::Final { send, preview_drawn: w > 0.0 && h > 0.0 };
            Phase::Ready { target: rec.target, words, delivery }
        }
        (Phase::Starting { rec, .. } | Phase::Listening { rec, .. }, Heard::Words(words)) => {
            let delivery = Delivery::Final { send: None, preview_drawn: false };
            Phase::Ready { target: rec.target, words, delivery }
        }
        (_, Heard::Failed(problem)) => {
            let until = problem.fix.is_none().then_some(now + ERROR_TIMEOUT);
            Phase::Failed { problem, until, notice: Notice::Shown }
        }
        (phase, _) => {
            d.phase = phase;
            return (false, None);
        }
    };
    (true, None)
}
