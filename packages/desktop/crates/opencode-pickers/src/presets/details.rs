//! When the highlighted model's details card shows beside the preset menu: what the model reads
//! (image, PDF, audio, video), whether it calls tools, who serves it and its context window. The
//! model dialog said this in its flyout ([`crate::flyout`]); the preset menu that replaced it
//! said it nowhere.
//!
//! - The first card waits [`REST`] seconds of the pointer or the arrow keys on a row.
//! - While one shows, and for [`LINGER`] seconds after the pointer leaves its row, the next
//!   row's replaces it at once, so moving through the list compares models.
//! - Only a pointer that moves points at a row: rows the list scrolls under a still pointer
//!   leave the card where it is.
//! - Typing, scrolling, starring a row and closing the menu put it away.

use rune::{Tracked, Tx};

use super::actions::ops;
use crate::{Kind, PickerHost, Pickers};

/// How long the pointer or the keys rest on a row before the first card opens.
const REST: f64 = 0.4;
/// How long a card outlasts the pointer leaving its row.
const LINGER: f64 = 0.3;
/// Slack for a timer the frame clock reaches a rounding error early.
const EPS: f64 = 1e-6;

/// The card's state, by the id of the row it is about.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Card {
    #[default]
    Hidden,
    /// The pointer or the keys are on `row`: its card opens at `due`.
    Resting { row: String, due: f64 },
    Shown { row: String },
    /// The pointer left `row`: its card stays until `due`.
    Lingering { row: String, due: f64 },
}

pub(super) enum Event<'a> {
    /// The pointer moved on `row`, or the arrow keys highlighted it.
    Pointed { row: &'a str, now: f64 },
    /// The pointer left `row`.
    Left { row: &'a str, now: f64 },
    /// The clock reached a deadline the machine asked to be woken at.
    Tick { now: f64 },
    Dismissed,
}

#[derive(Default)]
pub(super) struct Effects {
    /// Wake the poll at this time on the window's clock.
    wake: Option<f64>,
    /// The card on screen changed.
    redraw: bool,
}

impl Card {
    /// The row whose card is on screen.
    pub fn shown(&self) -> Option<&str> {
        match self {
            Card::Shown { row } | Card::Lingering { row, .. } => Some(row),
            Card::Hidden | Card::Resting { .. } => None,
        }
    }

    /// Whether `row` is already the one the pointer or the keys are on.
    fn points_at(&self, row: &str) -> bool {
        matches!(self, Card::Resting { row: on, .. } | Card::Shown { row: on } if on == row)
    }

    pub(super) fn step(&mut self, event: Event<'_>) -> Effects {
        let (next, effects) = match (&*self, event) {
            (Card::Resting { row: on, .. }, Event::Pointed { row, .. }) if on == row => return Effects::default(),
            (Card::Hidden | Card::Resting { .. }, Event::Pointed { row, now }) => {
                let due = now + REST;
                (Card::Resting { row: row.to_owned(), due }, Effects { wake: Some(due), redraw: false })
            }
            (Card::Shown { row: on } | Card::Lingering { row: on, .. }, Event::Pointed { row, .. }) => {
                (Card::Shown { row: row.to_owned() }, Effects { wake: None, redraw: on != row })
            }
            (Card::Resting { row: on, .. }, Event::Left { row, .. }) if on == row => (Card::Hidden, Effects::default()),
            (Card::Shown { row: on }, Event::Left { row, now }) if on == row => {
                let due = now + LINGER;
                (Card::Lingering { row: row.to_owned(), due }, Effects { wake: Some(due), redraw: false })
            }
            (Card::Resting { row, due }, Event::Tick { now }) if now + EPS >= *due => {
                (Card::Shown { row: row.clone() }, Effects { wake: None, redraw: true })
            }
            (Card::Lingering { due, .. }, Event::Tick { now }) if now + EPS >= *due => {
                (Card::Hidden, Effects { wake: None, redraw: true })
            }
            (Card::Resting { due, .. } | Card::Lingering { due, .. }, Event::Tick { .. }) => {
                return Effects { wake: Some(*due), redraw: false };
            }
            (Card::Shown { .. } | Card::Lingering { .. }, Event::Dismissed) => {
                (Card::Hidden, Effects { wake: None, redraw: true })
            }
            (Card::Resting { .. }, Event::Dismissed) => (Card::Hidden, Effects::default()),
            _ => return Effects::default(),
        };
        *self = next;
        effects
    }
}

/// Runs `event` through the machine and its effects. Says whether the card on screen changed.
fn run(s: &mut dyn ops::PresetOps, event: Event<'_>, tx: &mut Tx) -> bool {
    let mut next = (*s.pickers().preset_details).clone();
    let effects = next.step(event);
    if let Some(due) = effects.wake {
        tx.wake_at(due);
    }
    if next != *s.pickers().preset_details {
        Tracked::set(&mut s.pickers_mut().preset_details, next);
    }
    effects.redraw
}

/// The pointer at `at` (window points) on the row `id`. Rune also reports a move when the list
/// scrolls a row under a still pointer, at the point it was last seen: that is not pointing.
pub(super) fn row_pointed<S: PickerHost>(s: &mut S, id: &str, at: [f32; 2], tx: &mut Tx) {
    let pk = s.pickers();
    let moved = pk.preset_menu.pointer.replace(Some(at)).is_some_and(|was| was != at);
    if !moved || pk.preset_details.points_at(id) {
        return tx.live_only();
    }
    let now = tx.clock();
    if run(s, Event::Pointed { row: id, now }, tx) {
        tx.instant();
    } else {
        tx.live_only();
    }
}

/// The pointer left the row `id`.
pub(super) fn row_left<S: PickerHost>(s: &mut S, id: &str, tx: &mut Tx) {
    let now = tx.clock();
    run(s, Event::Left { row: id, now }, tx);
    tx.live_only();
}

/// The arrow keys moved the highlight.
pub(super) fn keyed(s: &mut dyn ops::PresetOps, tx: &mut Tx) {
    let id = s.pickers().preset_menu.active.clone();
    if id.is_empty() {
        return dismiss(s.pickers_mut());
    }
    let now = tx.clock();
    run(s, Event::Pointed { row: &id, now }, tx);
}

/// A wheel scroll moves the rows from beside the card.
pub(super) fn wheeled<S: PickerHost>(s: &mut S, tx: &mut Tx) {
    if matches!(*s.pickers().preset_details, Card::Hidden) {
        return tx.live_only();
    }
    dismiss(s.pickers_mut());
    tx.instant();
}

/// Puts the card away, in a handler that commits what it changes.
pub(super) fn dismiss(pk: &mut Pickers) {
    let mut next = (*pk.preset_details).clone();
    next.step(Event::Dismissed);
    if next != *pk.preset_details {
        Tracked::set(&mut pk.preset_details, next);
    }
}

/// Fires the card's due timer, and puts the card away with its menu.
pub fn poll<S: PickerHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    let pk = s.pickers();
    let event = match &*pk.preset_details {
        Card::Hidden => return false,
        _ if pk.open() != Some(Kind::Model) => Event::Dismissed,
        Card::Shown { .. } => return false,
        Card::Resting { .. } | Card::Lingering { .. } => Event::Tick { now },
    };
    run(s, event, tx)
}