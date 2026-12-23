//! Which list over the composer is open: the subagent capsule's activity list or the todo plan.
//! At most one at a time, and none once you leave the session.
//!
//! The activity list keeps its own machine (`opencode_feature_subagents::activity`), which holds
//! its detail panels and closes itself when the work ends; it reports each open and close here
//! through `SubagentsHost::on_activity_open_changed`, so this never says `Activity` while that
//! machine is shut.

use opencode_kernel::Slot;

use crate::App;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PillMenu {
    #[default]
    Closed,
    Activity,
    Todos,
}

pub(crate) static PILL_MENU: Slot<PillMenu> = Slot::new();

#[derive(Clone, Copy, Debug)]
enum Event {
    /// `menu` opened, replacing whichever was open.
    Opened(PillMenu),
    /// `menu` closed; a different one staying open is left alone.
    Closed(PillMenu),
    /// The session was left: everything closes.
    Dismissed,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Effects {
    /// Shut the activity machine, which another list replaced or a dismissal ended.
    close_activity: bool,
}

fn step(state: &mut PillMenu, event: Event) -> Effects {
    let prev = *state;
    let next = match event {
        Event::Opened(menu) => menu,
        Event::Closed(menu) if prev == menu => PillMenu::Closed,
        Event::Closed(_) => prev,
        Event::Dismissed => PillMenu::Closed,
    };
    *state = next;
    Effects { close_activity: prev == PillMenu::Activity && next != PillMenu::Activity }
}

fn apply(s: &mut App, event: Event) {
    let mut state = *s.kernel.slots.untracked(&PILL_MENU);
    let effects = step(&mut state, event);
    if state != *s.kernel.slots.untracked(&PILL_MENU) {
        *s.kernel.slots.get_mut(&PILL_MENU) = state;
    }
    if effects.close_activity {
        crate::subagents::shells::set_open(s, false);
    }
    if matches!(event, Event::Opened(menu) if menu != PillMenu::Closed)
        && matches!(rune::Tracked::untracked(&s.plugins).overlay, crate::plugin_host::Overlay::PillMenu { .. })
    {
        s.plugins.overlay = crate::plugin_host::Overlay::Closed;
    }
}

/// The open list, tracked.
pub fn current(s: &App) -> PillMenu {
    *s.kernel.slots.get(&PILL_MENU)
}

pub fn is_open(s: &App, menu: PillMenu) -> bool {
    current(s) == menu
}

/// Opens `menu`, closing whichever other list was open.
pub fn open(s: &mut App, menu: PillMenu) {
    apply(s, Event::Opened(menu));
}

/// Closes `menu` if it is the one open.
pub fn close(s: &mut App, menu: PillMenu) {
    apply(s, Event::Closed(menu));
}

/// Opens `menu` when `open`, else closes it.
pub fn set(s: &mut App, menu: PillMenu, open: bool) {
    apply(s, if open { Event::Opened(menu) } else { Event::Closed(menu) });
}

/// Closes every list, as leaving the session or project does.
pub fn dismiss(s: &mut App) {
    apply(s, Event::Dismissed);
    // The activity machine may be open on a detail panel this never heard of (a console row).
    crate::subagents::shells::set_open(s, false);
}
