//! One call, from the press of the button to the hang-up.

use std::collections::VecDeque;

use rune::machine::{Attempt, Effects};

use crate::protocol::{In, Out, Phase, Start, VERSION, Who};

/// Captions kept for a call. The card shows only the last of each side.
const CAPTIONS: usize = 12;

#[derive(Debug, Default)]
pub enum State {
    #[default]
    Idle,
    /// The server doesn't have the session yet, so nothing listens. A hang-up leaves the session be.
    Opening(Call),
    /// The voice program was launched, or was told to start again after a download.
    Starting(Call),
    /// The voice models are missing, and the user hasn't agreed to fetch them yet.
    Asking { call: Call, bytes: u64 },
    Downloading { call: Call, done: u64, total: u64 },
    Live { call: Call, live: Live },
    Failed { message: Box<str> },
    /// No call: the program was launched only to delete the voice models.
    Removing(Attempt),
}

#[derive(Debug, Clone)]
pub struct Call {
    /// Fences off what an earlier call's program still says.
    pub attempt: Attempt,
    pub title: Box<str>,
    pub start: Box<Start>,
}

#[derive(Debug)]
pub struct Live {
    pub phase: Phase,
    pub muted: bool,
    pub level: f32,
    pub captions: VecDeque<Caption>,
    /// The session waits for a choice, which is made on the screen and never by voice.
    pub deciding: bool,
    pub notice: Option<Box<str>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Caption {
    pub id: u64,
    pub who: Who,
    pub text: Box<str>,
}

#[derive(Debug)]
pub enum Event {
    Dial(Call),
    /// `Dial` for a session that is still being created.
    Wait(Call),
    /// The server has the session of the call.
    Made(Attempt),
    /// The session of the call couldn't be created. The app says why.
    Lost(Attempt),
    HangUp,
    Download,
    ToggleMute,
    Quiet,
    Dismiss,
    /// Deletes the voice models. Refused during a call, which needs them.
    Remove(Attempt),
    Said(Attempt, Out),
    /// The program is gone, or never started.
    Gone(Attempt, Box<str>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Launch(Attempt),
    Send(In),
    /// Ends the program: it is told to hang up, and stopped if it doesn't.
    Close,
    /// Tells the user how deleting the models went.
    Removed(Result<(), Box<str>>),
}

impl State {
    pub fn call(&self) -> Option<&Call> {
        match self {
            Self::Opening(call)
            | Self::Starting(call)
            | Self::Asking { call, .. }
            | Self::Downloading { call, .. }
            | Self::Live { call, .. } => Some(call),
            Self::Idle | Self::Failed { .. } | Self::Removing(_) => None,
        }
    }

    /// The run of the voice program that is under way.
    pub(crate) fn attempt(&self) -> Option<Attempt> {
        match self {
            Self::Removing(attempt) => Some(*attempt),
            _ => self.call().map(|call| call.attempt),
        }
    }
}

impl Live {
    fn new(phase: Phase, muted: bool) -> Self {
        Self { phase, muted, level: 0.0, captions: VecDeque::new(), deciding: false, notice: None }
    }

    /// The last thing `who` said.
    pub fn last(&self, who: Who) -> Option<&Caption> {
        self.captions.iter().rev().find(|c| c.who == who)
    }

    fn caption(&mut self, next: Caption) {
        if next.text.is_empty() {
            self.captions.retain(|c| c.id != next.id);
            return;
        }
        if let Some(same) = self.captions.iter_mut().rev().find(|c| c.id == next.id) {
            same.text = next.text;
            return;
        }
        if self.captions.len() == CAPTIONS {
            self.captions.pop_front();
        }
        self.captions.push_back(next);
    }
}

pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match event {
        Event::Dial(call) => {
            if state.attempt().is_some() {
                return Effects::none();
            }
            let attempt = call.attempt;
            *state = State::Starting(call);
            Effects::one(Effect::Launch(attempt))
        }
        Event::Wait(call) => {
            if state.attempt().is_none() {
                *state = State::Opening(call);
            }
            Effects::none()
        }
        Event::Made(attempt) => match std::mem::take(state) {
            State::Opening(call) if call.attempt == attempt => {
                *state = State::Starting(call);
                Effects::one(Effect::Launch(attempt))
            }
            other => {
                *state = other;
                Effects::none()
            }
        },
        Event::Lost(attempt) => {
            if matches!(state, State::Opening(call) if call.attempt == attempt) {
                *state = State::Idle;
            }
            Effects::none()
        }
        Event::Remove(attempt) => {
            if state.call().is_some() {
                return Effects::one(Effect::Removed(Err(opencode_i18n::t!("rune.voiceCall.busy").into())));
            }
            if state.attempt().is_some() {
                return Effects::none();
            }
            *state = State::Removing(attempt);
            Effects::one(Effect::Launch(attempt))
        }
        Event::HangUp => {
            if state.call().is_none() {
                return Effects::none();
            }
            *state = State::Idle;
            Effects::one(Effect::Close)
        }
        Event::Download => match std::mem::take(state) {
            State::Asking { call, bytes } => {
                *state = State::Downloading { call, done: 0, total: bytes };
                Effects::one(Effect::Send(In::Download))
            }
            other => {
                *state = other;
                Effects::none()
            }
        },
        // The program answers with its new state, so the button never shows a mute that isn't real.
        Event::ToggleMute => match state {
            State::Live { live, .. } => Effects::one(Effect::Send(In::Mute { on: !live.muted })),
            _ => Effects::none(),
        },
        Event::Quiet => match state {
            State::Live { .. } => Effects::one(Effect::Send(In::Quiet)),
            _ => Effects::none(),
        },
        Event::Dismiss => {
            match state {
                State::Failed { .. } => *state = State::Idle,
                State::Live { live, .. } => live.notice = None,
                _ => {}
            }
            Effects::none()
        }
        Event::Said(attempt, out) if state.attempt() == Some(attempt) => said(state, out),
        Event::Gone(attempt, message) if state.attempt() == Some(attempt) => fail(state, message),
        Event::Said(..) | Event::Gone(..) => Effects::none(),
    }
}

fn fail(state: &mut State, message: Box<str>) -> Effects<Effect> {
    if matches!(state, State::Removing(_)) {
        return removed(state, Err(message));
    }
    *state = State::Failed { message };
    Effects::one(Effect::Close)
}

fn removed(state: &mut State, result: Result<(), Box<str>>) -> Effects<Effect> {
    *state = State::Idle;
    let mut effects = Effects::one(Effect::Close);
    effects.push(Effect::Removed(result));
    effects
}

fn said(state: &mut State, out: Out) -> Effects<Effect> {
    match out {
        Out::Error { message } => return fail(state, message),
        Out::Hello { version } if version != VERSION => {
            return fail(state, opencode_i18n::t!("rune.voiceCall.version").into());
        }
        Out::Ended => {
            *state = State::Idle;
            return Effects::one(Effect::Close);
        }
        _ => {}
    }
    if let State::Live { live, .. } = state {
        heard(live, out);
        return Effects::none();
    }
    match (std::mem::take(state), out) {
        (State::Removing(attempt), Out::Hello { .. }) => {
            *state = State::Removing(attempt);
            Effects::one(Effect::Send(In::Remove))
        }
        (State::Removing(_), Out::Removed) => removed(state, Ok(())),
        (State::Starting(call), Out::Hello { .. }) | (State::Downloading { call, .. }, Out::Downloaded) => {
            let start = (*call.start).clone();
            *state = State::Starting(call);
            Effects::one(Effect::Send(In::Start(start)))
        }
        (State::Starting(call), Out::NeedsModels { bytes }) => {
            *state = State::Asking { call, bytes };
            Effects::none()
        }
        (State::Starting(call), Out::State { phase, muted }) => {
            *state = State::Live { call, live: Live::new(phase, muted) };
            Effects::none()
        }
        (State::Downloading { call, .. }, Out::Download { done, total }) => {
            *state = State::Downloading { call, done, total };
            Effects::none()
        }
        (same, _) => {
            *state = same;
            Effects::none()
        }
    }
}

fn heard(live: &mut Live, out: Out) {
    match out {
        Out::State { phase, muted } => {
            live.phase = phase;
            live.muted = muted;
        }
        Out::Caption { id, who, text } => live.caption(Caption { id, who, text }),
        Out::Level { value } => live.level = value.clamp(0.0, 1.0),
        Out::NeedsDecision { waiting } => live.deciding = waiting,
        Out::Notice { text } => live.notice = (!text.is_empty()).then_some(text),
        _ => {}
    }
}
