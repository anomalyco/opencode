//! With tabs off, the leader and a digit open pinned root sessions in pin order.

use crate::dialogs::session_list::pins;
use crate::features::events::Handled;
use crate::prelude::*;

pub fn install(tui: &Rc<Tui>) {
    let weak = tui.weak();
    let enabled = || Condition::when(bind!(weak, |tui| !tui.config().tabs.enabled && !tui.media.viewer_open()));
    let commands: Vec<TuiCommand> = (1..=9)
        .map(|slot| {
            TuiCommand::new(format!("session.quick_switch.{slot}"), bind!(weak, |tui, _, _| quick_switch(&tui, slot)))
                .bind(Bind::Off)
                .title(format!("Switch to session in quick slot {slot}"))
                .group("Session")
                .enabled(enabled())
        })
        .collect();
    let names: Vec<String> = commands.iter().filter_map(|command| command.id.clone()).collect();
    tui.settings.on_change(read_pins);
    pins::install(tui);
    tui.keymap.install(
        "quick switch",
        [
            KeymapLayer::global(commands),
            // `pinnedSessionBindingCommands`, bound only while tabs are off.
            KeymapLayer::global(Vec::new()).enabled(enabled()).bindings(names),
        ],
    );
}

/// `quickSwitch`: opens the session in `slot` (1-based), unless it is open already.
pub fn quick_switch(tui: &Tui, slot: usize) {
    let Some(target) = pins::slots(tui).into_iter().nth(slot - 1) else { return };
    tui.show_session(target);
}

/// `local.tsx`'s effect follows the pinned sessions' info, not every session's, so a pin whose read fails is not read
/// again on each flush. It also follows the pins, the connection and `tabs` ([`install`]).
pub(crate) fn sync(tui: &Tui, changes: &Changes) {
    if pins::list(tui).iter().any(|id| changes.has(id, Touched::INFO)) {
        read_pins(tui);
    }
}

/// Pins are global: with tabs off and a connection, reads each pinned session no page loaded and the server has, so
/// its slot and its row in the session list stay.
pub(crate) fn read_pins(tui: &Tui) {
    if tui.config().tabs.enabled || !crate::features::overlays::connected(tui) {
        return;
    }
    let pinned = pins::list(tui);
    let unread: Vec<SessionID> = tui
        .data
        .read(|state| pinned.into_iter().filter(|id| state.session(id).is_none() && !state.is_missing(id)).collect());
    for id in unread {
        crate::routes::session::form::quiet(tui, tui.data.session_sync(&id, false));
    }
}

pub(crate) fn event(tui: &Tui, event: &Handled) {
    if let Handled::SessionDeleted(event) = event {
        // The file loses the pin even when only another client had it.
        pins::prune(tui, &event.data.session_id);
    }
}
