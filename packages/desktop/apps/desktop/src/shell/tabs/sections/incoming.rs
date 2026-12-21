//! Incoming tabs dragged from another window over this window's sections list: the gap that
//! opens where the tab would land, and the slot it drops into.

use super::*;
use rune::Tx;

/// Places `tab` (from another window) over this list at window point `at` (view points times
/// the effective zoom), opening or moving the incoming gap. Returns whether the list changed.
pub(crate) fn set(s: &mut App, tab: &crate::tabs::Tab, at: [f32; 2], tx: &mut Tx) -> bool {
    if !on(s) {
        return false;
    }
    // Already held here: a drop skips landing entirely, so no gap may open for it — but its
    // card still follows the pointer (`held` keeps the drop empty).
    let held = s.tabs.iter().any(|t| t.uid_eq(tab.uid_str()));
    if items_window_box(s).is_none() {
        return false;
    }
    let zoom = s.effective_zoom();
    let at = at.map(|v| v / zoom);
    // One edge auto-scroll step now (its scroll is already accounted in the box below); while the
    // list keeps scrolling at this held point, the poll re-arms itself (see `poll_step`).
    let scrolled = super::ops::auto_scroll_at(s, at, tx);
    let Some(r) = items_window_box(s) else { return scrolled };
    let y = at[1] - r[1];
    let items = shown_items(s);
    let end = crate::view::sidebar::sections::look::section_style(s);
    let grouping = std::rc::Rc::new(super::grouping_with(s, Some(tab)));
    let event = drag::Event::Incoming { uid: tab.uid(), items, end, grouping, y, at, held };
    let redraw = apply(s, event);
    if matches!(&state(s).drag, drag::DragState::Incoming { uid, .. } if uid.as_str() == tab.uid_str()) {
        super::ops::set_incoming_tab(s, tab);
    }
    if redraw {
        tx.animated();
    }
    if scrolled && matches!(state(s).drag, drag::DragState::Incoming { .. }) {
        tx.wake_after(super::ops::AUTO_SCROLL_FRAME);
    }
    redraw || scrolled
}

/// The incoming tab left this list: close its gap.
pub(crate) fn leave(s: &mut App, tx: &mut Tx) -> bool {
    if !matches!(state(s).drag, drag::DragState::Incoming { .. }) {
        super::ops::clear_incoming_tab(s);
        return false;
    }
    s.kernel.slots.untracked(&LIVE).last_auto_scroll_at.set(None);
    let changed = apply(s, drag::Event::IncomingLeave);
    if changed {
        tx.animated();
    }
    changed
}

/// Takes the drop the incoming tab would land at, closing its gap.
pub(crate) fn take_drop(s: &mut App, tx: &mut Tx) -> Option<Drop> {
    if !matches!(state(s).drag, drag::DragState::Incoming { .. }) {
        return None;
    }
    let drop = state(s).drag.drop().cloned();
    s.kernel.slots.untracked(&LIVE).last_auto_scroll_at.set(None);
    let now = tx.clock();
    let reduced_motion = *s.appearance_state.reduced_motion;
    if apply(s, drag::Event::IncomingDrop { now, reduced_motion }) {
        tx.animated();
    }
    if let Some(until) = state(s).drag.land_due() {
        tx.wake_at(until);
    }
    drop
}

/// Steps `event` on a clone of the drag and installs it only when it really changed, so a
/// step that changes nothing does not bump the sections slot's Tracked version for its readers.
/// `Incoming` holds the pointer position (its card follows the pointer), so nearly every pointer
/// move does change it; a repeated position or an unchanged tick changes nothing. Returns whether
/// the step redrew.
fn apply(s: &mut App, event: drag::Event) -> bool {
    let mut next = state(s).drag.clone();
    let redraw = drag::step(&mut next, event) == drag::Effect::Redraw;
    if next != state(s).drag {
        let incoming = matches!(next, drag::DragState::Incoming { .. });
        state_mut(s).drag = next;
        if !incoming {
            super::ops::clear_incoming_tab(s);
        }
    }
    redraw
}

/// One tick of incoming edge auto-scroll, from the wake `set` armed while the incoming tab is
/// held at this list's edge (the drag repeats belong to the source window's gesture, so this
/// window drives its own with `wake_after`). Scrolls one step at the pointer the `Incoming`
/// state holds, recomputes the gap as the list moves under it, and re-arms only while the list
/// still scrolls — leaving or dropping ends the `Incoming` state, so no wake outlives it.
pub(super) fn poll_step(s: &mut App, tx: &mut Tx) -> bool {
    let (uid, at) = match &state(s).drag {
        drag::DragState::Incoming { uid, at, .. } => (uid.clone(), *at),
        _ => return false,
    };
    if !super::ops::auto_scroll_at(s, at, tx) {
        return false;
    }
    tx.wake_after(super::ops::AUTO_SCROLL_FRAME);
    // A tab this window already holds has no gap to move.
    if s.tabs.iter().any(|t| t.uid_eq(uid.as_str())) {
        return true;
    }
    let Some(r) = items_window_box(s) else { return true };
    let y = at[1] - r[1];
    apply(s, drag::Event::IncomingTick { y });
    true
}
