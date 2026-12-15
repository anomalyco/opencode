//! The Quote toolbar over a timeline selection and the composer's quote-comment editor, as
//! Desktop's `transitionQuote` (`packages/app/src/session/timeline/quote-machine.ts`) and
//! `transitionQuoteComment` (`packages/app/src/composer/quote-comment-machine.ts`) run them.
//!
//! A changed selection waits [`SETTLE`] without changing again before the toolbar reads it; the
//! wait keeps its attempt, so a timer for an earlier selection does nothing. An open toolbar
//! stays while a changed selection settles. Escape closes it for that selection, which stays
//! dismissed until the selection changes or clears. A selection being made with the pointer is
//! read once the pointer lets go.

use std::ops::Range;

use rune::machine::{Attempt, Effects, Seq};

/// `QUOTE_SETTLE_MS`.
pub const SETTLE: f64 = 0.15;

/// Which texts a selection covers and where, to tell one selection from another (`Range`).
pub type Ident = Vec<(String, Range<usize>)>;

/// What the toolbar offers to quote (`ActiveQuote`).
#[derive(Clone, Debug, PartialEq)]
pub struct Offer {
    pub session: String,
    pub text: String,
    pub truncated: bool,
    pub backward: bool,
}

/// A changed selection waiting to settle (`settle`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settle {
    pub attempt: Attempt,
    pub due: f64,
}

/// Mutually exclusive state carried while a selection settles.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Prior {
    #[default]
    None,
    Shown(Box<Offer>),
    Dismissed(Ident),
}

/// Explicit toolbar lifecycle state: one variant per mode so drag, settle, offer, and dismissal
/// can never drift out of sync.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Toolbar {
    #[default]
    Idle,
    /// Pointer drag in progress; read once released.
    Pressing,
    /// Selection waiting until `settle.due`.
    Settling { settle: Settle, prior: Prior },
    /// Toolbar showing for `Offer`.
    Shown(Box<Offer>),
    /// Escape closed the toolbar over `Ident`.
    Dismissed(Ident),
}

impl Toolbar {
    pub fn offer(&self) -> Option<&Offer> {
        match self {
            Self::Shown(o) | Self::Settling { prior: Prior::Shown(o), .. } => Some(o),
            _ => None,
        }
    }

    pub fn offer_mut(&mut self) -> Option<&mut Offer> {
        match self {
            Self::Shown(o) | Self::Settling { prior: Prior::Shown(o), .. } => Some(o),
            _ => None,
        }
    }

    pub fn settle_due(&self) -> Option<f64> {
        match self {
            Self::Settling { settle, .. } => Some(settle.due),
            _ => None,
        }
    }

    pub fn is_dismissed(&self) -> bool {
        matches!(self, Self::Dismissed(_) | Self::Settling { prior: Prior::Dismissed(_), .. })
    }
}

pub enum Event<'a> {
    /// The selection cleared; `dragging` is true only while a pointer drag is still active.
    Cleared { dragging: bool },
    /// Pointer drag started or updated.
    Dragging,
    /// Selection settled or updated while not dragging.
    Changed { now: f64 },
    /// The settle timer came due (`settle.ready`).
    Due { now: f64 },
    /// The settled selection as read now (`quote.measured`).
    Read { offer: Option<Offer>, ident: &'a Ident },
    /// Escape (`escape`).
    Escape { ident: Option<Ident> },
    /// The route, the composer's availability or a click took it away (`reset`).
    Reset,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Effect {
    WakeAt(f64),
    /// Read the selection now (`quote.read`).
    Read,
}

pub fn step(seq: &mut Seq, t: &mut Toolbar, event: Event<'_>) -> Effects<Effect> {
    match event {
        Event::Cleared { dragging: true } | Event::Dragging => {
            *t = Toolbar::Pressing;
            Effects::none()
        }
        Event::Cleared { dragging: false } | Event::Reset => {
            *t = Toolbar::Idle;
            Effects::none()
        }
        Event::Changed { now } => {
            let prior = match std::mem::take(t) {
                Toolbar::Shown(o) => Prior::Shown(o),
                Toolbar::Settling { prior, .. } => prior,
                Toolbar::Dismissed(ident) => Prior::Dismissed(ident),
                Toolbar::Idle | Toolbar::Pressing => Prior::None,
            };
            let settle = Settle { attempt: seq.next(), due: now + SETTLE };
            *t = Toolbar::Settling { settle, prior };
            Effects::one(Effect::WakeAt(settle.due))
        }
        Event::Due { now } => match t {
            Toolbar::Settling { settle, .. } if now + 1e-3 >= settle.due => Effects::one(Effect::Read),
            _ => Effects::none(),
        },
        Event::Read { offer, ident } => {
            match std::mem::take(t) {
                Toolbar::Settling { prior: Prior::Dismissed(d), .. } if &d == ident => {
                    *t = Toolbar::Dismissed(d);
                }
                Toolbar::Dismissed(d) if &d == ident => {
                    *t = Toolbar::Dismissed(d);
                }
                _ => *t = offer.map_or(Toolbar::Idle, |o| Toolbar::Shown(Box::new(o))),
            }
            Effects::none()
        }
        Event::Escape { ident } => {
            if t.offer().is_none() {
                return Effects::none();
            }
            *t = ident.map_or(Toolbar::Idle, Toolbar::Dismissed);
            Effects::none()
        }
    }
}

pub use super::comment::Comment;
