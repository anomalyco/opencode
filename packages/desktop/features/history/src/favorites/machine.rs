//! Explicit state machine for the Favorite messages dialog (`FavoritesDialog`): it opens on the
//! loaded session's saved messages at once, and a favorite whose message is older than the loaded
//! timeline pages the timeline back to it before jumping. `Failed` is a saved message that could
//! not be opened; choosing another tries again. Attempts keep counting across openings so a late
//! result from a closed dialog cannot land in the next one.

use opencode_i18n::Key;
use rune::machine::Effects;

use super::store::Favorite;

/// How long opening a favorite may page back before it fails.
pub const OPEN_SECS: f64 = 60.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenDialog {
    pub server: opencode_kit::servers::ServerKey,
    pub session: String,
    pub active: Option<String>,
    pub restore_composer: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum State<T = ()> {
    Closed {
        last: u32,
    },
    Browsing {
        attempt: u32,
        open: T,
    },
    Failed {
        attempt: u32,
        open: T,
    },
    Opening {
        attempt: u32,
        favorite: Favorite,
        due: f64,
        open: T,
    },
}

impl<T> Default for State<T> {
    fn default() -> Self {
        State::Closed { last: 0 }
    }
}

#[derive(Clone, Debug)]
pub enum Event<T = ()> {
    /// The dialog opened, carrying open-only dialog state `T`.
    Start(T),
    /// A saved favorite was chosen; `target` is the prompt row to jump to when its message is
    /// already loaded, `None` when the timeline must page back to it first.
    Selected {
        favorite: Favorite,
        target: Option<String>,
        now: f64,
    },
    Opened {
        attempt: u32,
        target: String,
    },
    OpenFailed {
        attempt: u32,
    },
    Disposed,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect<T = ()> {
    OpenLoad { attempt: u32, favorite: Favorite },
    Jump { target: String, open: T },
    Cancel,
    Closed(T),
}

impl<T> State<T> {
    pub fn is_open(&self) -> bool {
        !matches!(self, State::Closed { .. })
    }

    pub fn open_data(&self) -> Option<&T> {
        match self {
            State::Closed { .. } => None,
            State::Browsing { open, .. }
            | State::Failed { open, .. }
            | State::Opening { open, .. } => Some(open),
        }
    }

    pub fn open_data_mut(&mut self) -> Option<&mut T> {
        match self {
            State::Closed { .. } => None,
            State::Browsing { open, .. }
            | State::Failed { open, .. }
            | State::Opening { open, .. } => Some(open),
        }
    }

    pub fn opening(&self) -> bool {
        matches!(self, State::Opening { .. })
    }

    /// The note beside the list or in its empty state, if any.
    pub fn status(&self) -> Option<Key> {
        match self {
            State::Opening { .. } => Some(opencode_i18n::key!("dialog.jump.opening")),
            State::Failed { .. } => Some(opencode_i18n::key!("rune.favorites.unavailable")),
            _ => None,
        }
    }

    pub fn step(&mut self, event: Event<T>) -> Effects<Effect<T>> {
        let prev = std::mem::replace(self, State::Closed { last: 0 });
        let (next, effects) = match (prev, event) {
            (State::Closed { last }, Event::Start(open)) => {
                let attempt = last + 1;
                (State::Browsing { attempt, open }, Effects::none())
            }
            (state @ State::Closed { .. }, _) => (state, Effects::none()),
            (state, Event::Start(_)) => (state, Effects::none()),
            (
                State::Browsing { attempt, open }
                | State::Failed { attempt, open }
                | State::Opening { attempt, open, .. },
                Event::Disposed,
            ) => (
                State::Closed { last: attempt },
                Effects::two(Effect::Cancel, Effect::Closed(open)),
            ),
            (state @ State::Opening { .. }, Event::Selected { .. }) => (state, Effects::none()),
            (
                State::Browsing { attempt, open } | State::Failed { attempt, open },
                Event::Selected {
                    target: Some(target),
                    ..
                },
            ) => (
                State::Closed { last: attempt },
                Effects::two(Effect::Cancel, Effect::Jump { target, open }),
            ),
            (
                State::Browsing { attempt, open } | State::Failed { attempt, open },
                Event::Selected {
                    favorite,
                    target: None,
                    now,
                },
            ) => {
                let attempt = attempt + 1;
                (
                    State::Opening {
                        attempt,
                        favorite: favorite.clone(),
                        due: now + OPEN_SECS,
                        open,
                    },
                    Effects::one(Effect::OpenLoad { attempt, favorite }),
                )
            }
            (State::Opening { attempt, open, .. }, Event::Opened { attempt: a, target })
                if a == attempt =>
            {
                (
                    State::Closed { last: attempt },
                    Effects::one(Effect::Jump { target, open }),
                )
            }
            (State::Opening { attempt, open, .. }, Event::OpenFailed { attempt: a })
                if a == attempt =>
            {
                (State::Failed { attempt, open }, Effects::none())
            }
            (state, _) => (state, Effects::none()),
        };
        *self = next;
        effects
    }
}
