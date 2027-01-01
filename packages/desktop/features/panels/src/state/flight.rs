//! A pane an input handler or poll opens or closes flies on `SIDE_SPRING`, whatever else that
//! frame's poll lands.

use rune::Tx;

use crate::host::PanelsHost;

/// Whether a pane opened or closed since the last view commit. A frame's poll systems (and
/// same-frame follow-up polls after input handlers) share or merge into the commit's `Tx`, where
/// an unrelated `Tx::instant()` (waking a dormant plugin, hydrating a panel store/tree, or landing
/// a background fetch) would otherwise snap the pending pane flight at once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaneFlight {
    #[default]
    Idle,
    /// A pane opened or closed since the last view commit and has not yet committed.
    Owed,
}

/// Events driving [`PaneFlight`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneFlightEvent {
    /// A pane opened or closed.
    Moved,
    /// An explicit `{ instant: true }` request snapped the pane change.
    Cancelled,
    /// The frame's view committed the updated pane state.
    Committed,
    /// A poll pass ended; re-assert `Tx::animated` while a pane move is still owed for this frame.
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
            PaneFlightEvent::Cancelled | PaneFlightEvent::Committed => {
                *self = Self::Idle;
                None
            }
            PaneFlightEvent::PollEnded => (*self == Self::Owed).then_some(PaneFlightEffect::Animate),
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

/// Records that a pane opened or closed so same-frame poll passes keep the commit animated.
pub fn note_moved(host: &dyn PanelsHost) {
    if host.reduced_motion() || opencode_ui::style::settled_software() {
        return;
    }
    step(host, PaneFlightEvent::Moved);
}

/// Clears any pending pane flight when a caller explicitly asked for an instant change.
pub fn cancel(host: &dyn PanelsHost) {
    step(host, PaneFlightEvent::Cancelled);
}

/// Takes the flight owed by the pane tree being built, before the next frame's poll.
pub fn note_committed(host: &dyn PanelsHost) -> PaneFlight {
    let flight = host.side().pane_flight.get();
    if flight != PaneFlight::Idle {
        step(host, PaneFlightEvent::Committed);
    }
    flight
}

/// Call after each poll pass runs its systems: a pane opened or closed in this frame flies,
/// and any armed width or height slot whose seeding frame has latched launches.
pub fn end_poll(host: &dyn PanelsHost, tx: &mut Tx) {
    if step(host, PaneFlightEvent::PollEnded) == Some(PaneFlightEffect::Animate) {
        tx.animated();
    }
    crate::view::arm_pending_slots(host, tx);
}
