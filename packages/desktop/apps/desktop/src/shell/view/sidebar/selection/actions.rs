//! Bulk actions executed from the sidebar selection bar and bulk context menu
//! (`packages/app/src/shell/titlebar/sidebar-selection.tsx`, `opencode#69476`).

use opencode_kernel::AppOverlays as _;
use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::App;
use crate::session_menu::preferences::{self, Kind};
use crate::session_menu::{Spot, Target};
use crate::tabs::pins;

use super::model::{HideAction, PinTarget};
use super::{BULK_DELETE_OVERLAY_ID, SIDEBAR_SELECTION, clear, summary};

/// Takes the selected sessions to the server's archive (`inbox.archive`): the TUI list and
/// `--continue` skip them, and the toast offers them back (⌘Z).
pub(crate) fn archive_selected(s: &mut App, tx: &mut Tx) {
    let targets = summary(s).archivable;
    if targets.is_empty() {
        return;
    }
    clear(s, tx);
    for target in targets {
        let picked = Target::on(&target.server, &target.session_id, Spot::Row);
        crate::session_menu::run(s, &picked, "archive", tx);
    }
}

pub(crate) fn unarchive_selected(s: &mut App, tx: &mut Tx) {
    let targets = summary(s).unarchivable;
    if targets.is_empty() {
        return;
    }
    clear(s, tx);
    for target in targets {
        if target.items.iter().any(|i| i.nav_uid.is_some()) {
            crate::shell::navigation::hide::unhide(s, &target.server, &target.session_id);
        }
        if let Some(inbox_key) = target.items.iter().find_map(|i| i.inbox_key.as_deref()) {
            s.on_inbox_row(inbox_key, |s, id| s.unarchive_session(id));
            continue;
        }
        let id = target.session_id;
        crate::servers::runtime::with_server(s, &target.server, |s| {
            if s.session(&id)
                .or_else(|| s.inbox_archived().iter().find(|a| a.id == id))
                .is_none_or(|i| i.parent.is_none() && i.is_archived())
            {
                s.unarchive_session(&id);
            }
        });
    }
}

pub(crate) fn regenerate_selected_titles(s: &mut App, tx: &mut Tx) {
    let targets = summary(s).regenerable;
    if targets.is_empty() {
        return;
    }
    tx.instant();
    for target in targets {
        if !s.kernel.slots.get(&crate::session_menu::MENUS).generating(&target.server, &target.session_id) {
            crate::session_menu::generate_title::regenerate(s, &target.server, &target.session_id);
        }
    }
}

pub(crate) fn mark_selected_read(s: &mut App, tx: &mut Tx) {
    let targets = summary(s).unread;
    if targets.is_empty() {
        return;
    }
    tx.instant();
    for target in targets {
        let id = target.session_id;
        crate::servers::runtime::with_server(s, &target.server, |s| {
            crate::session_menu::unread::read(s, &id);
        });
    }
}

pub(crate) fn mark_selected_unread(s: &mut App, tx: &mut Tx) {
    let targets = summary(s).mark_unread_targets;
    if targets.is_empty() {
        return;
    }
    tx.instant();
    for target in targets {
        let srv = target.server;
        let id = target.session_id;
        crate::servers::runtime::with_server(s, &srv, |s| {
            let root = s.root_of(&id).to_owned();
            crate::session_menu::unread::set(s, &srv, &root, true);
        });
    }
}

pub(crate) fn toggle_pin_selected(s: &mut App, tx: &mut Tx) {
    let info = summary(s);
    if info.pin_targets.is_empty() {
        return;
    }
    clear(s, tx);
    for target in info.pin_targets {
        let Some(pin) = target.items.into_iter().find_map(|i| i.pin) else {
            continue;
        };
        let PinTarget::Nav(r) = pin.target;
        if info.all_pinned {
            pins::update(s, |doc| doc.unpin(&r));
        } else if !pin.pinned {
            pins::update(s, |doc| doc.pin(r));
        }
    }
}

pub(crate) fn toggle_mute_selected(s: &mut App, tx: &mut Tx) {
    let info = summary(s);
    if info.mute_targets.is_empty() {
        return;
    }
    tx.instant();
    let next_muted = !info.all_muted;
    for target in info.mute_targets {
        preferences::update(s, Kind::Muted, &target.server, &target.session_id, next_muted);
    }
}

/// Hides every selected session not archived, `picked` a Hide menu choice (`hide:<choice>`).
pub(crate) fn hide_selected(s: &mut App, picked: &str, tx: &mut Tx) {
    let info = summary(s);
    if info.hideable.is_empty() {
        return;
    }
    clear(s, tx);
    for target in info.hideable {
        let activity = info
            .hide_items
            .iter()
            .find_map(|HideAction::UntilReply { server, session_id, activity, .. }| {
                (*server == target.server && *session_id == target.session_id).then_some(*activity)
            })
            .unwrap_or(0);
        crate::shell::navigation::apply_hide(s, &target.server, &target.session_id, activity, picked, tx);
    }
}

pub(crate) fn close_selected_tabs(s: &mut App, tx: &mut Tx) {
    let tabs = summary(s).tabs;
    if tabs.is_empty() {
        return;
    }
    clear(s, tx);
    s.close_tabs_bulk(&tabs, tx);
}

pub(crate) fn confirm_delete_selected(s: &mut App, tx: &mut Tx) {
    let targets: Vec<(ServerKey, String)> = summary(s)
        .sessions
        .into_iter()
        .map(|t| (t.server, t.session_id))
        .collect();
    if targets.is_empty() {
        return;
    }
    s.kernel.slots.get_mut(&SIDEBAR_SELECTION).confirm_delete = Some(targets);
    tx.instant();
    s.on_overlay_opened(BULK_DELETE_OVERLAY_ID, None);
}

pub(crate) fn cancel_delete(s: &mut App, tx: &mut Tx) {
    if s.kernel.slots.untracked(&SIDEBAR_SELECTION).confirm_delete.is_none() {
        return;
    }
    s.kernel.slots.get_mut(&SIDEBAR_SELECTION).confirm_delete = None;
    tx.animated();
    s.on_overlay_closed(BULK_DELETE_OVERLAY_ID);
}

pub(crate) fn execute_delete_selected(s: &mut App, tx: &mut Tx) {
    let Some(targets) = s.kernel.slots.get_mut(&SIDEBAR_SELECTION).confirm_delete.take() else {
        return;
    };
    s.on_overlay_closed(BULK_DELETE_OVERLAY_ID);
    clear(s, tx);
    s.delete_sessions_bulk(targets, tx);
    tx.animated();
}
