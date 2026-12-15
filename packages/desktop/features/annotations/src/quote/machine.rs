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

/// Where a quotable text selection came from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Origin {
    /// The session's conversation timeline (`scroll-{session}`).
    #[default]
    Timeline,
    /// A rendered Markdown file in the Files pane (`scroll_key`, workspace path `path`).
    MarkdownFile { path: String, scroll_key: String },
}

/// What the toolbar offers to quote (`ActiveQuote`).
#[derive(Clone, Debug, PartialEq)]
pub struct Offer {
    pub session: String,
    pub origin: Origin,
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
    Pressing(Origin),
    /// Selection waiting until `settle.due`.
    Settling { origin: Origin, settle: Settle, prior: Prior },
    /// Toolbar showing for `Offer`.
    Shown(Box<Offer>),
    /// Escape closed the toolbar over `Ident`.
    Dismissed { origin: Origin, ident: Ident },
}

impl Toolbar {
    pub fn owner(&self) -> Option<&Origin> {
        match self {
            Self::Idle => None,
            Self::Pressing(o) | Self::Settling { origin: o, .. } | Self::Dismissed { origin: o, .. } => Some(o),
            Self::Shown(o) => Some(&o.origin),
        }
    }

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
        matches!(self, Self::Dismissed { .. } | Self::Settling { prior: Prior::Dismissed(_), .. })
    }
}

pub enum Event<'a> {
    /// The watched selection cleared; carries `Some(origin)` only when a drag is still active.
    Cleared { dragging: Option<Origin> },
    /// Pointer drag started/updated in `Origin`.
    Dragging(Origin),
    /// Selection settled or updated in `Origin` while not dragging.
    Changed { origin: Origin, now: f64 },
    /// The settle timer came due (`settle.ready`).
    Due { now: f64 },
    /// The settled selection as read now (`quote.measured`).
    Read { offer: Option<Offer>, ident: &'a Ident },
    /// Escape (`escape`).
    Escape { ident: Option<Ident> },
    /// The route, panel visibility, or a click took it away (`reset`).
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
        Event::Cleared { dragging: Some(origin) } | Event::Dragging(origin) => {
            *t = Toolbar::Pressing(origin);
            Effects::none()
        }
        Event::Cleared { dragging: None } | Event::Reset => {
            *t = Toolbar::Idle;
            Effects::none()
        }
        Event::Changed { origin, now } => {
            let prior = match std::mem::take(t) {
                Toolbar::Shown(o) if o.origin == origin => Prior::Shown(o),
                Toolbar::Settling { origin: prev, prior, .. } if prev == origin => prior,
                Toolbar::Dismissed { origin: prev, ident } if prev == origin => Prior::Dismissed(ident),
                _ => Prior::None,
            };
            let settle = Settle { attempt: seq.next(), due: now + SETTLE };
            *t = Toolbar::Settling { origin, settle, prior };
            Effects::one(Effect::WakeAt(settle.due))
        }
        Event::Due { now } => match t {
            Toolbar::Settling { settle, .. } if now + 1e-3 >= settle.due => Effects::one(Effect::Read),
            _ => Effects::none(),
        },
        Event::Read { offer, ident } => {
            match std::mem::take(t) {
                Toolbar::Settling { origin, prior: Prior::Dismissed(d), .. } if &d == ident => {
                    *t = Toolbar::Dismissed { origin, ident: d };
                }
                Toolbar::Dismissed { origin, ident: d } if &d == ident => {
                    *t = Toolbar::Dismissed { origin, ident: d };
                }
                _ => *t = offer.map_or(Toolbar::Idle, |o| Toolbar::Shown(Box::new(o))),
            }
            Effects::none()
        }
        Event::Escape { ident } => {
            let Some(origin) = t.offer().map(|o| o.origin.clone()) else {
                return Effects::none();
            };
            *t = ident.map_or(Toolbar::Idle, |ident| Toolbar::Dismissed { origin, ident });
            Effects::none()
        }
    }
}

pub use super::comment::Comment;
