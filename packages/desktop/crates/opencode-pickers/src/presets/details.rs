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

use rune::{Tracked, Tx, WakeKey};

use super::actions::ops;
use crate::{Kind, PickerHost, Pickers};

/// How long the pointer or the keys rest on a row before the first card opens.
const REST: f64 = 0.4;
/// How long a card outlasts the pointer leaving its row.
const LINGER: f64 = 0.3;
/// Slack for a timer the frame clock reaches a rounding error early.
const EPS: f64 = 1e-6;
/// Unique even ASCII `WakeKey` (`b"prs_dtl0"`, LSB `0`) for preset details card timers.
const PRESET_DETAILS_WAKE_KEY: WakeKey = WakeKey::new(0x7072_735f_6474_6c30);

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

#[derive(Clone, Copy, Default)]
enum Wake { #[default] Keep, At(f64), Cancel }

#[derive(Default)]
pub(super) struct Effects {
    /// Change to the keyed wake on the window's clock.
    wake: Wake,
    /// The card on screen changed.
    redraw: bool,
}

/// Planned mutation of [`Card`], avoiding `Card` / `row` clones when unchanged or moved in place.
enum Change { Set(Card), Promote, Linger(f64) }

impl Change {
    fn apply(self, card: &mut Card) {
        match self {
            Change::Set(next) => *card = next,
            Change::Promote => if let Card::Resting { row, .. } | Card::Lingering { row, .. } = card {
                let row = std::mem::take(row);
                *card = Card::Shown { row };
            },
            Change::Linger(due) => if let Card::Shown { row } = card {
                let row = std::mem::take(row);
                *card = Card::Lingering { row, due };
            },
        }
    }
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

    fn plan(&self, event: Event<'_>) -> (Option<Change>, Effects) {
        let fx = |wake, redraw| Effects { wake, redraw };
        let hide = |wake, redraw| (Some(Change::Set(Card::Hidden)), fx(wake, redraw));
        match (self, event) {
            (Card::Resting { row: on, .. } | Card::Shown { row: on }, Event::Pointed { row, .. }) if on == row => {
                (None, Effects::default())
            }
            (Card::Hidden | Card::Resting { .. }, Event::Pointed { row, now }) => {
                let due = now + REST;
                (Some(Change::Set(Card::Resting { row: row.to_owned(), due })), fx(Wake::At(due), false))
            }
            (Card::Shown { .. }, Event::Pointed { row, .. }) => {
                (Some(Change::Set(Card::Shown { row: row.to_owned() })), fx(Wake::Keep, true))
            }
            (Card::Lingering { row: on, .. }, Event::Pointed { row, .. }) if on == row => {
                (Some(Change::Promote), fx(Wake::Cancel, false))
            }
            (Card::Lingering { .. }, Event::Pointed { row, .. }) => {
                (Some(Change::Set(Card::Shown { row: row.to_owned() })), fx(Wake::Cancel, true))
            }
            (Card::Resting { row: on, .. }, Event::Left { row, .. }) if on == row => hide(Wake::Cancel, false),
            (Card::Shown { row: on }, Event::Left { row, now }) if on == row => {
                let due = now + LINGER;
                (Some(Change::Linger(due)), fx(Wake::At(due), false))
            }
            (Card::Resting { due, .. }, Event::Tick { now }) if now + EPS >= *due => {
                (Some(Change::Promote), fx(Wake::Cancel, true))
            }
            (Card::Lingering { due, .. }, Event::Tick { now }) if now + EPS >= *due => hide(Wake::Cancel, true),
            (Card::Resting { due, .. } | Card::Lingering { due, .. }, Event::Tick { .. }) => {
                (None, fx(Wake::At(*due), false))
            }
            (Card::Shown { .. }, Event::Dismissed) => hide(Wake::Keep, true),
            (Card::Lingering { .. }, Event::Dismissed) => hide(Wake::Cancel, true),
            (Card::Resting { .. }, Event::Dismissed) => hide(Wake::Cancel, false),
            _ => (None, Effects::default()),
        }
    }
}

/// Runs `event` through the machine and its effects. Says whether the card on screen changed.
fn run(s: &mut dyn ops::PresetOps, event: Event<'_>, tx: &mut Tx) -> bool {
    let (change, effects) = Tracked::untracked(&s.pickers().preset_details).plan(event);
    match effects.wake {
        Wake::Keep => {}
        Wake::At(due) => tx.wake_at_key(PRESET_DETAILS_WAKE_KEY, due),
        Wake::Cancel => tx.cancel_wake(PRESET_DETAILS_WAKE_KEY),
    }
    if let Some(change) = change {
        change.apply(&mut s.pickers_mut().preset_details);
    }
    effects.redraw
}

/// The pointer at `at` (window points) on the row `id`. Rune also reports a move when the list
/// scrolls a row under a still pointer, at the point it was last seen: that is not pointing.
pub(super) fn row_pointed<S: PickerHost>(s: &mut S, id: &str, at: [f32; 2], tx: &mut Tx) {
    let pk = s.pickers();
    let moved = Tracked::untracked(&pk.preset_menu).pointer.replace(Some(at)).is_some_and(|was| was != at);
    if !moved || Tracked::untracked(&pk.preset_details).points_at(id) {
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
    let pk = s.pickers();
    let active: &str = &Tracked::untracked(&pk.preset_menu).active;
    if active.is_empty() {
        run(s, Event::Dismissed, tx);
        return;
    }
    if Tracked::untracked(&pk.preset_details).points_at(active) {
        return;
    }
    let id = active.to_owned();
    let now = tx.clock();
    run(s, Event::Pointed { row: &id, now }, tx);
}

/// A wheel scroll moves the rows from beside the card.
pub(super) fn wheeled<S: PickerHost>(s: &mut S, tx: &mut Tx) {
    if matches!(Tracked::untracked(&s.pickers().preset_details), Card::Hidden) {
        return tx.live_only();
    }
    run(s, Event::Dismissed, tx);
    tx.instant();
}

/// Puts the card away, in a handler that commits what it changes.
/// Callers outside this module omit `Tx` (including `init_open`), so an armed wake is left to
/// fire once (or be replaced by `wake_at_key`) and drain as a no-op on [`Card::Hidden`].
pub(super) fn dismiss(pk: &mut Pickers) {
    if !matches!(Tracked::untracked(&pk.preset_details), Card::Hidden) {
        *pk.preset_details = Card::Hidden;
    }
}

/// Fires the card's due timer, and puts the card away with its menu.
pub fn poll<S: PickerHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    let pk = s.pickers();
    let event = match Tracked::untracked(&pk.preset_details) {
        Card::Hidden => return false,
        _ if pk.open() != Some(Kind::Model) => Event::Dismissed,
        Card::Shown { .. } => return false,
        Card::Resting { .. } | Card::Lingering { .. } => Event::Tick { now },
    };
    run(s, event, tx)
}
