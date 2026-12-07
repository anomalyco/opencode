//! A pane a poll opens or closes flies on `SIDE_SPRING`, whatever else that poll lands.

use rune::Tx;

use crate::host::PanelsHost;

/// Whether a pane opened or closed since this frame's poll began. The poll's systems share one
/// `Tx`, whose last `instant()` or `animated()` wins, so a system after the one that moved the
/// pane (a reply's link checks landing, the stream) would otherwise snap the flight at once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaneFlight {
    #[default]
    Idle,
    /// A pane opened or closed since the poll began.
    Owed,
}

/// Events driving [`PaneFlight`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneFlightEvent {
    /// A pane opened or closed.
    Moved,
    /// An explicit `{ instant: true }` request snapped the pane change.
    Cancelled,
    /// The frame's poll begins: a pane an input handler moved flew in that handler's commit.
    PollBegan,
    /// The frame's poll ended.
    PollEnded,
}

/// Effects returned by [`PaneFlight::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneFlightEffect {
    /// Animate the poll's commit (`Tx::animated`).
    Animate,
}

impl PaneFlight {
    pub fn step(&mut self, event: PaneFlightEvent) -> Option<PaneFlightEffect> {
        match event {
            PaneFlightEvent::Moved => {
                *self = Self::Owed;
                None
            }
            PaneFlightEvent::Cancelled | PaneFlightEvent::PollBegan => {
                *self = Self::Idle;
                None
            }
            PaneFlightEvent::PollEnded => (std::mem::take(self) == Self::Owed).then_some(PaneFlightEffect::Animate),
        }
    }
}

/// Steps the side state's [`PaneFlight`] without dirtying the `Tracked` slot it lives in.
pub(super) fn step(host: &dyn PanelsHost, event: PaneFlightEvent) -> Option<PaneFlightEffect> {
    let cell = &host.side().pane_flight;
    let mut flight = cell.get();
    let effect = flight.step(event);
    cell.set(flight);
    effect
}

/// Records that a pane opened or closed during the current poll so [`end_poll`] animates it.
pub fn note_moved(host: &dyn PanelsHost) {
    step(host, PaneFlightEvent::Moved);
}

/// Clears any pending poll pane flight when a caller explicitly asked for an instant change.
pub fn cancel(host: &dyn PanelsHost) {
    step(host, PaneFlightEvent::Cancelled);
}

/// Call before the frame's poll runs its systems.
pub fn begin_poll(host: &dyn PanelsHost) {
    step(host, PaneFlightEvent::PollBegan);
}

/// Call after the frame's poll ran its systems: a pane one of them moved flies.
pub fn end_poll(host: &dyn PanelsHost, tx: &mut Tx) {
    if step(host, PaneFlightEvent::PollEnded) == Some(PaneFlightEffect::Animate) {
        tx.animated();
    }
}
