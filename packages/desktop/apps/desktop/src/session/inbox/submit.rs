//! The composer's submit, as far as Rune's needs a lifecycle (`composer/machine.ts`
//! `ComposerSubmitState`): a send pressed while a session opens or a fresh draft's choices
//! load is held rather than dropped. A change of draft or destination cancels the send.

use opencode_kit::servers::ServerKey;
use rune::Tx;
use rune::machine::{Attempt, Effects, Seq};

use crate::connect::ConnectHost;
use crate::connect::picker_reads::DraftChoices;
use crate::send::SubmitMode;
use crate::{App, Route};

#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Idle,
    /// Enter (or ⌘⏎ / Alt+⏎) on `draft` in `route`'s composer while it opened.
    Held { attempt: Attempt, mode: SubmitMode, draft: String, route: Route },
    /// A draft tab can change folder or server without changing its route.
    Catalog { mode: SubmitMode, draft: String, route: Route, server: ServerKey, directory: String, deadline: f64 },
}

#[derive(Default)]
pub struct Submit {
    pub state: State,
    seq: Seq,
}

pub enum Event<'a> {
    Pressed { mode: SubmitMode, draft: String, route: Route },
    WaitingForCatalog { mode: SubmitMode, server: ServerKey, directory: String, draft: String, route: Route, deadline: f64 },
    Cancel,
    /// What the window shows now, after a frame: the draft, the route, and whether the session
    /// still opens.
    Settled { draft: &'a str, route: &'a Route, opening: bool },
}

#[derive(Debug, PartialEq)]
pub enum Effect {
    Submit { mode: SubmitMode },
}

impl Submit {
    pub fn step(&mut self, event: Event<'_>) -> Effects<Effect> {
        match (&self.state, event) {
            (State::Idle, Event::Pressed { mode, draft, route }) => {
                self.state = State::Held { attempt: self.seq.next(), mode, draft, route };
                Effects::none()
            }
            (State::Idle, Event::WaitingForCatalog { mode, draft, route, server, directory, deadline }) => {
                self.state = State::Catalog { mode, draft, route, server, directory, deadline };
                Effects::none()
            }
            (_, Event::Cancel) => {
                self.state = State::Idle;
                Effects::none()
            }
            (State::Held { mode, draft, route, .. } | State::Catalog { mode, draft, route, .. }, Event::Settled { draft: now, route: at, opening, .. }) => {
                if draft != now || route != at {
                    self.state = State::Idle;
                    return Effects::none();
                }
                if opening {
                    return Effects::none();
                }
                let mode = *mode;
                self.state = State::Idle;
                Effects::one(Effect::Submit { mode })
            }
            _ => Effects::none(),
        }
    }
}

impl App {
    pub(crate) fn hold_for_catalog(&mut self, mode: SubmitMode, tx: &mut Tx) {
        // Network retries can run indefinitely. Never send an old draft on a later reconnect.
        const LIMIT: std::time::Duration = std::time::Duration::from_secs(2);
        let event = Event::WaitingForCatalog {
            mode,
            deadline: *self.clock + LIMIT.as_secs_f64(),
            draft: self.composer.text.clone(),
            route: (*self.route).clone(),
            directory: self.draft_dir().to_owned(),
            server: crate::servers::runtime::active(self).clone(),
        };
        self.queue.submit.step(event);
        tx.wake_after(LIMIT);
    }

    /// Holds a send pressed while the session opens. True when it was held.
    pub(crate) fn hold_submit(&mut self, mode: SubmitMode) -> bool {
        if self.opening.is_none() {
            return false;
        }
        let event = Event::Pressed { mode, draft: self.composer.text.clone(), route: (*self.route).clone() };
        self.queue.submit.step(event);
        true
    }
}

pub(crate) fn choices_failed(s: &mut App) {
    crate::status_toast::say(s, opencode_i18n::t!("rune.send.failed"), opencode_i18n::t!("rune.send.choicesFailed"));
}

/// Each frame: a held send goes through once the session has opened, or ends when its draft or
/// route changed. True when it went.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if s.queue.submit.state == State::Idle {
        return false;
    }
    if crate::location_missing::replaces_composer(s) {
        s.queue.submit.step(Event::Cancel);
        return false;
    }
    if let State::Catalog { server, directory, route, draft, deadline, .. } = &s.queue.submit.state {
        if server != crate::servers::runtime::active(s) || directory != s.draft_dir() || route != &*s.route || draft != &s.composer.text {
            s.queue.submit.step(Event::Cancel);
            return false;
        }
        let choices = s.picker_reads().draft_choices(directory);
        if *s.clock >= *deadline || !s.server_connected() || choices == DraftChoices::Unavailable {
            s.queue.submit.step(Event::Cancel);
            choices_failed(s);
            return true;
        }
        if choices == DraftChoices::Loading {
            return false;
        }
    }
    let event = Event::Settled { draft: &s.composer.text, route: &s.route, opening: s.opening.is_some() };
    let mut sent = false;
    for effect in s.queue.submit.step(event) {
        let Effect::Submit { mode } = effect;
        s.submit_mode(mode, tx);
        sent = true;
    }
    sent
}
